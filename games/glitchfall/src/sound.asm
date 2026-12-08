; GLITCHFALL – music and sound effects player (runs in the bottom IRQ)
;
; Five channels: 0-2 play the song on SID voices 1-3, 3-4 play effects on
; voices 2 and 3. An effect owns its voice while it plays; the song channel of
; that voice keeps its timing and comes back with its next note. Data and
; byte code: tools/music.py → gen/music.asm.
;
; The main program only posts requests (music_play, sfx_play); the IRQ starts
; them, so no channel state is ever changed under the player's feet.

NCH = 5

!zone sound_init
sound_init
        ldx #$18
        lda #0
-       sta $d400,x
        dex
        bpl -
        ldx #NCH - 1
-       sta sc_on,x
        sta sc_mute,x
        dex
        bpl -
        sta music_req
        sta sfx_req
        sta sfx_req + 1
        lda #$0f
        sta $d418
        rts

; A = song: starts with the next frame.
!zone music_play
music_play
        clc
        adc #1
        sta music_req
        rts

; A = effect: posted for its voice (or the other effect voice when that is
; free or plays something less important). Keeps X and Y.
!zone sfx_play
sfx_play
        stx snd_sx
        sty snd_sy
        tay
        ldx sfx_voice,y         ; 1 / 2 → slot 0 / 1
        dex
        jsr .try
        bcc .done
        txa
        eor #1
        tax
        jsr .try
.done   ldx snd_sx
        ldy snd_sy
        rts
        ; slot X free enough for effect Y? then post it (carry clear)
.try    lda sfx_req,x
        beq +
        stx snd_mt
        tax
        lda sfx_prio - 1,x      ; a request is pending: keep the stronger
        ldx snd_mt
        cmp sfx_prio,y
        beq +
        bcs .no
+       lda sc_on + 3,x
        beq .post
        lda sc_prio + 3,x
        cmp sfx_prio,y
        beq .post
        bcs .no
.post   tya
        clc
        adc #1
        sta sfx_req,x
        clc
        rts
.no     sec
        rts

; One frame of the player (bottom IRQ). Uses only its own zero page.
!zone sound_frame
sound_frame
        lda music_req
        beq .sfx
        ldx #0
        stx music_req
        sec
        sbc #1
        sta snd_t0
        asl
        adc snd_t0              ; song × 3
        tay
        ldx #0
-       lda song_lo,y
        sta sc_seql,x
        lda song_hi,y
        sta sc_seqh,x
        lda #0
        sta sc_ord,x
        sta sc_mute,x
        sta sc_ins,x
        lda #1
        sta sc_cnt,x
        sta sc_on,x
        jsr snd_next_pat        ; first pattern (or off)
        iny
        inx
        cpx #3
        bne -
        ldy snd_t0              ; filter setup per song
        lda song_res,y
        sta $d417
        lda song_mode,y
        sta $d418
        lda song_cmin,y
        sta $d416
        sta snd_cut
        sta snd_cmin
        lda song_cmax,y
        sta snd_cmax
        lda song_cspd,y
        sta snd_cspd
.sfx    ldx #1
-       lda sfx_req,x
        beq +
        tay
        dey
        lda #0
        sta sfx_req,x
        lda sfx_prio,y
        sta sc_prio + 3,x
        lda sfx_pat,y
        tay
        lda pat_lo,y
        sta sc_ppl + 3,x
        lda pat_hi,y
        sta sc_pph + 3,x
        lda #1
        sta sc_cnt + 3,x
        sta sc_on + 3,x
        sta sc_mute + 1,x       ; the song channel of that voice waits
+       dex
        bpl -
        ; channels
        ldx #NCH - 1
-       lda sc_on,x
        beq +
        jsr chan_tick
+       dex
        bpl -
        ; filter cutoff sweep
        lda snd_cspd
        beq .r
        lda snd_cut
        clc
        adc snd_cspd
        cmp snd_cmax
        bcs .flip
        cmp snd_cmin
        bcc .flip
        sta snd_cut
        sta $d416
.r      rts
.flip   lda snd_cspd
        eor #$ff
        clc
        adc #1
        sta snd_cspd
        rts

; Song channel X: next pattern from its order list (or off at the end).
; Keeps X and Y.
!zone snd_next_pat
snd_next_pat
        sty snd_sy2
-       lda sc_seql,x
        sta snd_ptr
        lda sc_seqh,x
        sta snd_ptr + 1
        ldy sc_ord,x
        lda (snd_ptr),y
        cmp #$fe
        bcc .pat
        bne .stop
        iny                     ; $fe n: jump
        lda (snd_ptr),y
        sta sc_ord,x
        jmp -
.stop   lda #0
        sta sc_on,x
        beq .np_r
.pat    inc sc_ord,x
        tay
        lda pat_lo,y
        sta sc_ppl,x
        lda pat_hi,y
        sta sc_pph,x
.np_r   ldy snd_sy2
        rts

; ------------------------------------------------------------ channel tick
!zone chan_tick
chan_tick
        dec sc_cnt,x
        beq .fetch
        lda sc_cnt,x            ; release: drop the gate before the note ends
        ldy sc_ins,x
        cmp ins_rel,y
        bne .fr
        lda #0
        sta sc_gate,x
        jmp .frame
.fetch  lda sc_ppl,x
        sta snd_ptr
        lda sc_pph,x
        sta snd_ptr + 1
        ldy #0
.byte   lda (snd_ptr),y
        iny
        cmp #$ff
        beq .end
        cmp #$c0
        bcc +
        and #$1f
        sta sc_ins,x
        jmp .byte
+       cmp #$80
        bcc +
        and #$3f
        adc #0                  ; carry set: +1
        sta sc_dur,x
        jmp .byte
+       pha
        tya
        clc
        adc snd_ptr
        sta sc_ppl,x
        lda #0
        adc snd_ptr + 1
        sta sc_pph,x
        lda sc_dur,x
        sta sc_cnt,x
        pla
        cmp #$60
        bcc .note
        bne .fr                 ; tie
        lda #0                  ; rest
        sta sc_gate,x
        jmp .frame
.fr     jmp .frame
.end    cpx #3
        bcs .sfx_end
        jsr snd_next_pat
        lda sc_on,x
        bne .fetch
        jmp .gate_off
.sfx_end
        lda #0
        sta sc_on,x
.gate_off
        lda #0
        sta sc_gate,x
        ldy sc_voff,x
        lda sc_ctrl,x
        and #$fe
        sta $d404,y
        rts

.note   sta sc_note,x
        ldy sc_ins,x
        lda ins_wave,y
        sta sc_wpos,x
        lda ins_pw,y
        sta sc_pwh,x
        lda #0
        sta sc_pwl,x
        sta sc_vib,x
        lda ins_pws,y
        sta sc_pws,x
        lda ins_vdel,y
        sta sc_vdel,x
        lda #1
        sta sc_gate,x
        ; vibrato step: 1/8 of the semitone above
        lda sc_note,x
        tay
        lda freq_lo + 1,y
        sec
        sbc freq_lo,y
        sta snd_t0
        lda freq_hi + 1,y
        sbc freq_hi,y
        lsr
        ror snd_t0
        lsr
        ror snd_t0
        lsr
        ror snd_t0
        sta sc_vdh,x
        lda snd_t0
        sta sc_vdl,x
        ; a song channel owns its voice again unless an effect plays there
        cpx #3
        bcs +
        cpx #0
        beq +
        lda sc_on + 2,x
        bne .frame
        lda #0
        sta sc_mute,x
+       jsr .may
        bcs .frame
        sty snd_t1
        ldy sc_ins,x
        lda ins_sr,y
        pha
        lda ins_ad,y
        ldy snd_t1
        sta $d405,y
        pla
        sta $d406,y
        lda #$08                ; hard restart: test bit for one write
        sta $d404,y

        ; ---------------------------------------------------- every frame
.frame  ldy sc_wpos,x
        lda wave_ctrl,y
        cmp #$ff
        bne +
        lda wave_note,y
        sta sc_wpos,x
        tay
        lda wave_ctrl,y
+       sta sc_ctrl,x
        lda wave_note,y
        bmi .abs
        cmp #$40
        bcc +
        sbc #$80                ; negative offset (carry set)
+       clc
        adc sc_note,x
        jmp +
.abs    and #$7f
+       tay
        lda freq_lo,y
        sta snd_fl
        lda freq_hi,y
        sta snd_fh
        inc sc_wpos,x
        ; vibrato
        ldy sc_ins,x
        lda ins_vib,y
        beq .pulse
        lda sc_vdel,x
        beq +
        dec sc_vdel,x
        jmp .pulse
+       inc sc_vib,x
        lda sc_vib,x
        and #7
        tay
        lda vib_tri,y           ; -2..2
        beq .pulse
        bmi .vneg
        tay
-       lda snd_fl
        clc
        adc sc_vdl,x
        sta snd_fl
        lda snd_fh
        adc sc_vdh,x
        sta snd_fh
        dey
        bne -
        beq .pulse
.vneg   eor #$ff
        tay
        iny
-       lda snd_fl
        sec
        sbc sc_vdl,x
        sta snd_fl
        lda snd_fh
        sbc sc_vdh,x
        sta snd_fh
        dey
        bne -
        ; pulse width sweep, bouncing between $200 and $e00
.pulse  lda sc_pws,x
        beq .write
        bmi .pdown
        clc
        adc sc_pwl,x
        sta sc_pwl,x
        bcc .write
        inc sc_pwh,x
        lda sc_pwh,x
        cmp #$0e
        bcc .write
        bcs .pflip
.pdown  clc
        adc sc_pwl,x
        sta sc_pwl,x
        bcs .write
        dec sc_pwh,x
        lda sc_pwh,x
        cmp #$02
        bcs .write
.pflip  lda sc_pws,x
        eor #$ff
        clc
        adc #1
        sta sc_pws,x
.write  jsr .may
        bcs .r
        lda snd_fl
        sta $d400,y
        lda snd_fh
        sta $d401,y
        lda sc_pwl,x
        sta $d402,y
        lda sc_pwh,x
        sta $d403,y
        lda sc_ctrl,x
        ora sc_gate,x
        sta $d404,y
.r      rts

; May channel X write its voice? Carry clear and Y = voice offset if so.
.may    ldy sc_voff,x
        cpx #3
        bcs .yes
        lda sc_mute,x
        bne .no
.yes    clc
        rts
.no     sec
        rts

!zone sound_tables
sc_voff !byte 0, 7, 14, 7, 14
vib_tri !byte 0, 1, 2, 1, 0, $ff, $fe, $ff
; per song: resonance/routing ($D417), mode/volume ($D418), cutoff sweep
song_res  !byte $c1, $a1, $81
song_mode !byte $1f, $1f, $1f
song_cmin !byte $18, $20, $10
song_cmax !byte $70, $40, $50
song_cspd !byte 1, 0, 1

!source "gen/music.asm"
