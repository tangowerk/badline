; GLITCHFALL – a fixed shooter for the Commodore 64
; (C) 2026 tangowerk – MIT licence, see ../LICENSE
;
; Build: acme -f cbm -o glitchfall.prg src/main.asm   (from games/glitchfall)

!cpu 6510
!to "glitchfall.prg", cbm

!source "src/const.asm"
!ifndef PROFILE { PROFILE = 0 }

; ---------------------------------------------------------------- BASIC
* = $0801
        !word .eol, 2026
        !byte $9e
        !text "2061"
        !byte 0
.eol    !word 0

* = $080d
start
        sei
        cld
        ldx #$ff
        txs
        lda #$35
        sta $01
        lda #$7f
        sta $dc0d
        sta $dd0d
        lda $dc0d
        lda $dd0d
        lda #0
        sta $d01a
        sta $d015
        lda #$ff
        sta $d019
        ; vectors
        lda #<nmi
        sta $fffa
        lda #>nmi
        sta $fffb
        lda #<irq_bottom
        sta $fffe
        lda #>irq_bottom
        sta $ffff
        ; joystick ports read cleanly: no keyboard column selected
        lda #$ff
        sta $dc02
        sta $dc00
        lda #0
        sta $dc03
        ; VIC bank 3
        lda $dd02
        ora #3
        sta $dd02
        lda $dd00
        and #$fc
        sta $dd00
        jsr copy_data
        ; random seed (never zero)
        lda $d012
        ora #1
        sta rnd_lo
        lda #$a7
        sta rnd_hi
        ; variables start at zero (high score!)
        lda #<vars
        sta ptr0
        lda #>vars
        sta ptr0 + 1
        ldx #>(vars_end - vars) + 1
        lda #0
        tay
-       sta (ptr0),y
        iny
        bne -
        inc ptr0 + 1
        dex
        bne -
        jsr sound_init
        lda #1
        sta $d01a
        jsr title_start         ; sets up its raster chain, cli
!zone main_loop
main_loop
        ; one logic frame per display frame; a frame that overran is caught
        ; up at once (at most two behind, else the lag is forgotten)
        lda frame
        cmp gframes
        beq main_loop
        sec
        sbc gframes
        cmp #3
        bcc +
        ldx frame
        dex
        stx gframes
+       inc gframes
        bne +
        inc gframes + 1
+       lda game_mode
        beq +
        jsr game_frame
        jmp main_loop
+       jsr title_frame
        jmp main_loop

; ------------------------------------------------------------ data copy
!macro copy .src, .dst, .len {
        lda #<.src
        sta ptr0
        lda #>.src
        sta ptr0 + 1
        lda #<.dst
        sta ptr1
        lda #>.dst
        sta ptr1 + 1
        ldx #>(.len + 255)
        jsr copy_pages
}

!zone copy_data
copy_data
        ; charset → $C800, sprites → $E000
        +copy charset_bin, CHARSET, 2048
        +copy sprites_bin, SPRITES, sprites_end - sprites_bin
        ; title charset → $D000 (RAM under I/O)
        lda #$34
        sta $01
        +copy titlecharset_bin, TCHARSET, 2048
        lda #$35
        sta $01
        rts

!zone copy_pages
copy_pages
        ldy #0
-       lda (ptr0),y
        sta (ptr1),y
        iny
        bne -
        inc ptr0 + 1
        inc ptr1 + 1
        dex
        bne -
        rts

; ---------------------------------------------------------------- game
!zone game_start
game_start
        sei
        lda #1
        sta game_mode
        lda #0
        sta $d015
        sta $d021
        lda #<irq_bottom        ; game raster chain
        sta $fffe
        lda #>irq_bottom
        sta $ffff
        lda #$1b
        sta $d011
        lda #LINE_BOTTOM
        sta $d012
        lda #$ff
        sta $d019
        cli
        lda #SONG_GAME
        jsr music_play
        lda #SFX_START
        jsr sfx_play
        ; VIC setup for the game
        lda #D018_GAME
        sta $d018
        lda #DGREY
        sta $d022
        sta $d025
        lda #WHITE
        sta $d023
        sta $d026
        lda #$ff
        sta $d01c
        lda #0
        sta $d01b
        sta $d017
        sta $d01d
        sta border
        sta shake
        sta flash
        sta fx_bg
        sta fx_glitch
        lda #D018_GAME
        sta fx_d018
        lda #$1b
        sta d011_pf
        lda #$10
        sta d016_pf
        ; screen
        ldx #0
-       lda #BLANK
        sta SCREEN,x
        sta SCREEN + $100,x
        sta SCREEN + $200,x
        sta SCREEN + $2e8,x
        lda #BLACK
        sta COLRAM,x
        sta COLRAM + $100,x
        sta COLRAM + $200,x
        sta COLRAM + $2e8,x
        inx
        bne -
        ; objects off
        ldx #NV - 1
        lda #T_FREE
-       sta o_type,x
        dex
        bpl -
        lda #0
        sta score
        sta score + 1
        sta score + 2
        lda #$03
        sta next_life
        lda #0
        sta next_life + 1
        sta dual
        lda #2
        sta lives
        lda #$01
        sta wave_bcd
        jsr mplex_init
        jsr stars_init
        jsr player_init
        jsr hud_init
        lda #0
        sta wave
        sta anim_frame
        jmp wave_start
game_restart = game_start

; With PROFILE = 1 (acme -DPROFILE=1): prof_max[n] = most raster lines/2 step
; n of game_frame took (n = 0..14); read it from RAM after a run.
!macro step .n, .routine {
        jsr .routine
        !if PROFILE {
        ldx #.n
        jsr prof_mark
        }
}

!zone game_frame
game_frame
        !if PROFILE { jsr prof_start }
        +step 0, read_joy
        +step 1, form_sway       ; first: the redraw must be done before the top IRQ
        +step 2, form_anim
        +step 3, stars_move
        +step 4, player_update
        +step 5, shots_update
        +step 6, flyers_update
        +step 7, eshots_update
        +step 8, fx_update
        +step 9, pshot_hits
        +step 10, ship_hits
        +step 11, state_update
        +step 12, hud_update
        jsr screen_fx
        +step 13, mplex_build
        rts

!if PROFILE {
prof_line
-       lda $d012
        sta prof_tmp
        lda $d011
        sta prof_tmp2
        lda $d012
        cmp prof_tmp
        bne -                   ; crossed a line between the reads: again
        lda prof_tmp2
        asl
        lda prof_tmp
        ror
        rts                     ; A = line / 2
prof_tmp  !byte 0
prof_cur  !byte 0
prof_logi !byte 0
prof_log  !fill 64, 0
prof_tmp2 !byte 0
prof_start
        jsr prof_line
        sta prof_last
        sta prof_first
        rts
prof_mark
        jsr prof_line
        sta prof_cur
        tay
        sec
        sbc prof_last
        bcs +
        adc #156
+       sta prof_cur_steps,x
        cmp prof_max,x
        bcc +
        sta prof_max,x
+       cmp #40                 ; > 80 lines: log step, lines/2, state, start
        bcc +
        pha
        lda prof_logi
        and #60
        tay
        txa
        sta prof_log,y
        pla
        sta prof_log + 1,y
        lda gstate
        sta prof_log + 2,y
        lda prof_last
        sta prof_log + 3,y
        lda prof_logi
        clc
        adc #4
        sta prof_logi
        ldy prof_cur
+       ldy prof_cur
        sty prof_last
        tya
        sec
        sbc prof_first
        bcs +
        adc #156
+       cmp prof_max + 15
        bcc +
        sta prof_max + 15
+       cpx #13                 ; last step: keep the slowest frame's steps
        bne +
        cmp prof_slow + 15
        bcc +
        sta prof_slow + 15
        ldy #13
-       lda prof_cur_steps,y
        sta prof_slow,y
        dey
        bpl -
        lda gstate
        sta prof_slow + 14
+       rts
prof_cur_steps !fill 16, 0
prof_slow      !fill 16, 0
prof_last  !byte 0
prof_first !byte 0
prof_max   !fill 16, 0
prof_hud   !byte 0
prof_irq_in   !byte 0
prof_irq_max  !byte 0
prof_irq_who  !byte 0
prof_irq_line !byte 0
}

; ------------------------------------------------------ screen effects
; flash: background flash frames left (white → grey → black); shake: frames
; of border flicker; fx_glitch: frames the playfield shows the logo charset
; every other frame (the death glitch).
!zone screen_fx
screen_fx
        lda #BLACK
        ldx flash
        beq +
        dec flash
        lda flash_bg,x
+       sta fx_bg
        lda #BLACK
        ldx shake
        beq +
        dec shake
        lda frame
        and #3
        tax
        lda shake_border,x
+       sta border
        lda #D018_GAME
        ldx fx_glitch
        beq +
        dec fx_glitch
        jsr rand
        and #3
        bne +
        lda #D018_GLITCH
+       sta fx_d018
        rts
flash_bg     !byte BLACK, BLACK, DGREY, GREY, LGREY, WHITE, WHITE, WHITE, WHITE
shake_border !byte RED, BLACK, LRED, DGREY

; ------------------------------------------------------------- sound
!source "src/sound.asm"
!zone sfx_calls
sfx_shot  lda #SFX_SHOT
          jmp sfx_play
sfx_extra lda #SFX_EXTRA
          jmp sfx_play
sfx_hit   lda #SFX_HIT
          jmp sfx_play
sfx_boom  lda #SFX_BOOM
          jmp sfx_play
sfx_die   lda #SFX_DIE
          jmp sfx_play
sfx_dive  lda #SFX_DIVE
          jmp sfx_play
sfx_eshot lda #SFX_ESHOT
          jmp sfx_play
sfx_chip  lda #SFX_CHIP
          jmp sfx_play

!source "src/irq.asm"
!source "src/mplex.asm"
!source "src/obj.asm"
!source "src/stars.asm"
!source "src/player.asm"
!source "src/hud.asm"
!source "src/enemies.asm"
!source "src/title.asm"

!source "gen/tables.asm"

; ------------------------------------------------------------- binaries
!zone charset_bin
charset_bin
        !binary "gen/charset.bin"
!zone titlecharset_bin
titlecharset_bin
        !binary "gen/titlecharset.bin"
!zone sprites_bin
sprites_bin
        !binary "gen/sprites.bin"
!zone sprites_end
sprites_end
!zone enemyanim_bin
enemyanim_bin
        !binary "gen/enemyanim.bin"
!zone logoscreen_bin
logoscreen_bin
        !binary "gen/logoscreen.bin"
!zone code_end
code_end

; ------------------------------------------------------------ variables
; Not part of the PRG: uninitialised RAM above the code (below $C000).
* = (code_end + 255) & $ff00
; public game state (documented in README for tools and the badline agent)
!zone vars
vars
!zone score
score       !skip 3             ; BCD, high byte first
!zone hiscore
hiscore     !skip 3
!zone lives
lives       !skip 1             ; spare ships
!zone wave_bcd
wave_bcd    !skip 1
!zone ship_x
ship_x      !skip 2             ; sprite x of the ship
!zone ship_dead
ship_dead   !skip 1
!zone dual
dual        !skip 1             ; dual-shot frames left
!zone next_life
next_life   !skip 2
!zone hud_dirty
hud_dirty   !skip 1
!zone fire_cool
fire_cool   !skip 1
; sound player channels (NCH = 5)
sc_on       !skip 5
sc_mute     !skip 5
sc_seql     !skip 5
sc_seqh     !skip 5
sc_ord      !skip 5
sc_ppl      !skip 5
sc_pph      !skip 5
sc_dur      !skip 5
sc_cnt      !skip 5
sc_note     !skip 5
sc_ins      !skip 5
sc_wpos     !skip 5
sc_pwl      !skip 5
sc_pwh      !skip 5
sc_pws      !skip 5
sc_vib      !skip 5
sc_vdel     !skip 5
sc_vdl      !skip 5
sc_vdh      !skip 5
sc_gate     !skip 5
sc_ctrl     !skip 5
sc_prio     !skip 5
music_req   !skip 1
sfx_req     !skip 2
snd_sx      !skip 1
snd_sy      !skip 1
snd_sy2     !skip 1
snd_mt      !skip 1
snd_cut     !skip 1
snd_cmin    !skip 1
snd_cmax    !skip 1
snd_cspd    !skip 1
fx_bg       !skip 1
ly_acc      !skip 3
ly_dy       !skip 3
fx_d018     !skip 1
fx_glitch   !skip 1
; title
tl_t        !skip 1
tl_theta    !skip 1
tl_burst    !skip 1
tl_next     !skip 1
tl_d022     !skip 1
tl_d023     !skip 1
tmp_d010    !skip 1
ts_pos      !skip 2
ts_x        !skip 1
ts_xl       !skip 8
ts_xh       !skip 8
ts_y        !skip 8
ts_col      !skip 8
tbar        !skip 41
tglitch     !skip 41
tsbar       !skip 8
; virtual sprites
!zone v_y
v_y         !skip NV
; x, colour and pointer share the object arrays (no copies in obj_show)
v_xl        = c_xl
v_xh        = c_xh
v_col       = o_col
v_ptr       = o_ptr
!zone sorder
sorder      !skip NV
; display lists (2 × 32)
!zone d_y
d_y         !skip 64
!zone d_xl
d_xl        !skip 64
!zone d_d010
d_d010      !skip 64
!zone d_col
d_col       !skip 64
!zone d_ptr
d_ptr       !skip 64
; objects
!zone o_type
o_type      !skip NV
!zone o_xl
o_xl        !skip NV
!zone o_xh
o_xh        !skip NV
!zone o_yl
o_yl        !skip NV
!zone o_yh
o_yh        !skip NV
!zone o_vx
o_vx        !skip NV
!zone o_vxf
o_vxf       !skip NV
!zone o_vyf
o_vyf       !skip NV
!zone o_xf
o_xf        !skip NV
!zone o_yf
o_yf        !skip NV
!zone o_vy
o_vy        !skip NV
!zone o_ptr
o_ptr       !skip NV
!zone o_col
o_col       !skip NV
!zone o_timer
o_timer     !skip NV
!zone o_ang
o_ang       !skip NV
!zone o_angf
o_angf      !skip NV
!zone o_spd
o_spd       !skip NV
!zone o_state
o_state     !skip NV
!zone o_slot
o_slot      !skip NV
!zone o_pl
o_pl        !skip NV
!zone o_ph
o_ph        !skip NV
!zone o_cnt
o_cnt       !skip NV
!zone o_turn
o_turn      !skip NV
!zone o_mir
o_mir       !skip NV
!zone o_anim
o_anim      !skip NV
; stars
!zone st_xl
st_xl       !skip NSTARS
!zone st_xh
st_xh       !skip NSTARS
!zone st_yl
st_yl       !skip NSTARS
!zone st_yh
st_yh       !skip NSTARS
!zone st_spdl
st_spdl     !skip NSTARS
!zone st_spdh
st_spdh     !skip NSTARS
!zone st_layer
st_layer    !skip NSTARS
!zone st_row
st_row      !skip NSTARS
!zone st_celll
st_celll    !skip NSTARS
!zone st_cellh
st_cellh    !skip NSTARS
!zone c_xl
c_xl        !skip NV            ; cached pixel position (collisions)
!zone c_xh
c_xh        !skip NV
!zone c_y
c_y         !skip NV
!zone o_turnh
o_turnh     !skip NV
!zone st_col
st_col      !skip NSTARS
!zone st_crow
st_crow     !skip NSTARS
!zone f_state
f_state     !skip 32            ; formation slots (FS_…)
!zone f_hits
f_hits      !skip 32
!zone slot_chr
slot_chr    !skip 32            ; first char of the slot's picture
!zone slot_colr
slot_colr   !skip 32            ; its colour RAM value
!zone vars_end
vars_end
!if vars_end > $c000 { !error "variables run into the screen" }
