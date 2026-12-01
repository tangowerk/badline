; Waveform audio probe for M6b (own code): plays every waveform and combination
; (tri, saw, pulse, noise, ST, PT, PS, PST) at 110, 440 and 1760 Hz on voice 1 of the
; SID at BASE (placeholder, filled in by sed/xtask), 1 s per tone with 0.2 s gaps,
; filter off, volume 15, sustain 15. ~29 s in total, recorded by
; `cargo xtask u64-oracle <prg> --audio 31 --profile none`. Done flag: $02 = $A5.

* = $0801
!byte $0b,$08,$0a,$00,$9e,$32,$30,$36,$31,$00,$00,$00
* = $080d
        sei
        lda #$7f
        sta $dc0d
        sta $dd0d
        lda $dc0d
        lda $dd0d
        lda #0
        sta $d011
        sta BASE+$17       ; no filter routing
        sta BASE+$05       ; attack 0, decay 0
        sta BASE+$02
        lda #$08           ; pulse width $800
        sta BASE+$03
        lda #$f0           ; sustain 15, release 0
        sta BASE+$06
        lda #$0f
        sta BASE+$18
        ldx #0
wave:   ldy #0
freq:   lda flo,y
        sta BASE+$00
        lda fhi,y
        sta BASE+$01
        lda waves,x
        ora #$01
        sta BASE+$04       ; gate on
        lda #50
        jsr frames
        lda waves,x
        sta BASE+$04       ; gate off (release 0)
        lda #10
        jsr frames
        iny
        cpy #3
        bne freq
        inx
        cpx #8
        bne wave
        lda #0
        sta BASE+$04
        lda #$a5
        sta $02
        jmp *

; wait A frames (raster line 256 edge)
frames: sta cnt
fw1:    bit $d011
        bpl fw1
fw2:    bit $d011
        bmi fw2
        dec cnt
        bne fw1
        rts

cnt:    !byte 0
waves:  !byte $10, $20, $40, $80, $30, $50, $60, $70
; 110, 440, 1760 Hz (PAL: f = Hz * 2^24 / 985248)
flo:    !byte <1873, <7493, <29972
fhi:    !byte >1873, >7493, >29972
