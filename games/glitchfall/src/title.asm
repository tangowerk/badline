; GLITCHFALL – title screen
;
; Screen TSCREEN with the title charset (font + logo cells). Raster chain:
;   t_top    (line 20)   VIC setup, the 8 sprites of the figure-eight
;   t_logo   (line 62)   41 lines: background colour (raster bars seen through
;                        the letters) and XSCROLL (glitch slices) per line,
;                        each written in the right border for the next line
;   t_scroll (line 238)  copper bar behind the scroller, 38 columns + XSCROLL
;   t_bottom (line 252)  frame counter, music
; The logo is multicolour: inside = $D021, bevel = $D022/$D023, outside = colour
; RAM black. Below the logo the screen is hires.

LOGO_ROW    = 2
LOGO_COL    = 2
LOGO_LINE0  = 51 + LOGO_ROW * 8 - 1     ; raster line before the logo's first
LOGO_LINES  = 41
T_SCROLL_ROW = 24
T_SCROLL_LINE0 = 51 + T_SCROLL_ROW * 8 - 1
T_FIRE_ROW  = 18
T_HIGH_ROW  = 20
D016_LOGO   = $14                       ; multicolour, 38 columns (hides the
                                        ; XSCROLL gap), XSCROLL 4

; ------------------------------------------------------------------ start
!zone title_start
title_start
        sei
        lda #0
        sta game_mode
        sta $d015
        sta $d020
        sta $d021
        ; screen: blank, colour RAM white
        ldx #0
-       lda #BLANK
        sta TSCREEN,x
        sta TSCREEN + $100,x
        sta TSCREEN + $200,x
        sta TSCREEN + $2e8,x
        lda #WHITE
        sta COLRAM,x
        sta COLRAM + $100,x
        sta COLRAM + $200,x
        sta COLRAM + $2e8,x
        inx
        bne -
        ; logo rows: solid black multicolour cells, then the logo (35 × 5)
        ldx #5 * 40 - 1
-       lda #255
        sta TSCREEN + LOGO_ROW * 40,x
        lda #8 + BLACK
        sta COLRAM + LOGO_ROW * 40,x
        dex
        cpx #$ff
        bne -
        lda #<logo_bin
        sta ptr0
        lda #>logo_bin
        sta ptr0 + 1
        lda #<(TSCREEN + LOGO_ROW * 40 + LOGO_COL)
        sta ptr1
        lda #>(TSCREEN + LOGO_ROW * 40 + LOGO_COL)
        sta ptr1 + 1
        ldx #5
.lrow   ldy #34
-       lda (ptr0),y
        sta (ptr1),y
        dey
        bpl -
        lda ptr1 + 1
        pha
        clc
        adc #>(COLRAM - TSCREEN)
        sta ptr1 + 1
        ldy #34
        lda #8 + BLACK
-       sta (ptr1),y
        dey
        bpl -
        pla
        sta ptr1 + 1
        lda ptr0
        clc
        adc #35
        sta ptr0
        bcc +
        inc ptr0 + 1
+       lda ptr1
        clc
        adc #40
        sta ptr1
        bcc +
        inc ptr1 + 1
+       dex
        bne .lrow
        ; texts
        ldx #0
-       lda t_texts,x
        bmi +
        sta TSCREEN + T_FIRE_ROW * 40 + 11,x
        inx
        bne -
+       ldx #0
-       lda t_texts2,x
        bmi +
        sta TSCREEN + T_HIGH_ROW * 40 + 12,x
        inx
        bne -
+       ldx #0                  ; high score digits
        ldy #0
-       lda hiscore,x
        lsr
        lsr
        lsr
        lsr
        ora #$30
        sta TSCREEN + T_HIGH_ROW * 40 + 23,y
        iny
        lda hiscore,x
        and #$0f
        ora #$30
        sta TSCREEN + T_HIGH_ROW * 40 + 23,y
        iny
        inx
        cpx #3
        bne -
        ldx #5
        lda #YELLOW
-       sta COLRAM + T_HIGH_ROW * 40 + 23,x
        dex
        bpl -
        ldx #0
-       lda t_texts3,x
        bmi +
        sta TSCREEN + 22 * 40 + 11,x
        lda #GREY
        sta COLRAM + 22 * 40 + 11,x
        inx
        bne -
+       ; scroller row: black text on the copper bar
        ldx #39
        lda #BLACK
-       sta COLRAM + T_SCROLL_ROW * 40,x
        dex
        bpl -
        lda #0
        sta ts_pos
        sta ts_pos + 1
        lda #7
        sta ts_x
        ; sprites: multicolour enemies
        lda #$ff
        sta $d01c
        lda #DGREY
        sta $d025
        lda #WHITE
        sta $d026
        lda #0
        sta $d01d
        sta $d017
        sta $d01b
        sta tl_burst
        lda #90
        sta tl_next
        ldx #LOGO_LINES - 1
        lda #D016_LOGO
-       sta tglitch,x
        dex
        bpl -
        lda #WHITE
        sta tl_d022
        lda #GREY
        sta tl_d023
        ; raster chain
        lda #<t_bottom
        sta $fffe
        lda #>t_bottom
        sta $ffff
        lda #$1b
        sta $d011
        lda #252
        sta $d012
        lda #$ff
        sta $d019
        lda #SONG_TITLE
        jsr music_play
        cli
        rts

; ------------------------------------------------------------- per frame
!zone title_frame
title_frame
        jsr read_joy
        lda joy_new
        and #$10
        beq +
        jmp game_start
+       inc tl_t
        jsr title_bars
        jsr title_glitch
        jsr title_sprites
        jsr title_scroll
        ; "PRESS FIRE" colour cycle
        lda tl_t
        lsr
        lsr
        sta tmp0
        ldx #17
-       txa
        clc
        adc tmp0
        and #15
        tay
        lda fire_cols,y
        sta COLRAM + T_FIRE_ROW * 40 + 11,x
        dex
        bpl -
        rts

; Background colours of the logo lines: a gradient that rolls down through
; the letters, bent by a sine.
!zone title_bars
title_bars
        ldx #LOGO_LINES - 1
-       txa
        asl
        clc
        adc tl_t
        tay
        lda sine,y
        lsr
        lsr
        lsr
        lsr
        lsr                     ; 0..7
        sta tmp0
        txa
        sec
        sbc tl_t
        clc
        adc tmp0
        and #63
        tay
        lda bar_grad,y
        sta tbar,x
        dex
        bpl -
        lda #BLACK              ; the line below the logo
        sta tbar + LOGO_LINES - 1
        ; scroller bar: 8 lines of a slower ramp
        ldx #7
-       txa
        asl
        clc
        adc tl_t
        lsr
        and #15
        tay
        lda scroll_grad,y
        sta tsbar,x
        dex
        bpl -
        rts

; Every few seconds the logo glitches for 14 frames: random slices of lines
; shift sideways, the bevel colours flicker, a zap sounds.
!zone title_glitch
title_glitch
        lda tl_burst
        bne .on
        dec tl_next
        bne .r
        lda #14
        sta tl_burst
        lda #SFX_ZAP
        jsr sfx_play
.on     dec tl_burst
        beq .off
        ldx #LOGO_LINES - 1
.run    jsr rand
        and #7                  ; run length 1..8
        tay
        iny
        jsr rand
        and #3
        bne .calm               ; three of four runs stay put
        jsr rand
        and #7
        ora #$10
        bne .fill
.calm   lda #D016_LOGO
.fill   sta tglitch,x
        dex
        bmi +
        dey
        bne .fill
        beq .run
+       jsr rand
        and #15
        tay
        lda glitch_cols,y
        sta tl_d022
        jsr rand
        and #15
        tay
        lda glitch_cols,y
        sta tl_d023
.r      rts
.off    ldx #LOGO_LINES - 1
        lda #D016_LOGO
-       sta tglitch,x
        dex
        bpl -
        lda #WHITE
        sta tl_d022
        lda #GREY
        sta tl_d023
        jsr rand
        and #127
        adc #100
        sta tl_next
        rts

; Eight enemies on a figure eight: x = sin θ, y = sin 2θ, each looking where
; it flies (atan2 of the step to θ + 2).
!zone title_sprites
title_sprites
        lda tl_t
        and #1
        bne +
        inc tl_theta
+       ldx #7
.spr    stx tmp7
        txa
        asl
        asl
        asl
        asl
        asl
        clc
        adc tl_theta
        sta tmp6                ; θ of sprite X
        jsr .pos
        lda tmp0
        sta ts_xl,x
        lda tmp1
        sta ts_xh,x
        lda tmp2
        sta ts_y,x
        ; heading
        lda tmp6
        clc
        adc #3
        sta tmp6
        jsr .pos
        lda tmp0
        sec
        sbc ts_xl,x
        sta dxl
        lda tmp1
        sbc ts_xh,x
        sta dxh
        lda tmp2
        sec
        sbc ts_y,x
        sta dyl
        lda #0
        sbc #0
        sta dyh
        jsr atan2
        ldx tmp7
        clc
        adc #8
        lsr
        lsr
        lsr
        lsr
        sta tmp3
        txa
        and #3
        tay
        lda title_type,y
        tay
        lda type_col,y
        sta ts_col,x
        tya
        asl
        asl
        asl
        asl
        ora tmp3
        clc
        adc #SPR0 + SPR_ENEMY0_0
        sta TSPRPTR,x
        dex
        bpl .spr
        rts
        ; θ in tmp6 → sprite position tmp0/tmp1, tmp2 (keeps X in tmp7)
.pos    ldy tmp6
        lda sine,y              ; 0..255, 128 = centre
        sta tmp0
        lda #0
        sta tmp1
        ; x = 44 + sine (0..255) + sine/4  → 44..363? keep within 24..330
        lda tmp0
        lsr
        lsr
        clc
        adc tmp0
        sta tmp0
        bcc +
        inc tmp1
+       lda tmp0
        clc
        adc #20
        sta tmp0
        bcc +
        inc tmp1
+       tya
        asl
        tay
        lda sine,y
        lsr
        lsr
        lsr                     ; 0..31
        sta tmp2
        lsr
        clc
        adc tmp2                ; 0..47
        adc #126
        sta tmp2
        ldx tmp7
        rts

; Smooth scroller on the bottom row (1 px per frame).
!zone title_scroll
title_scroll
        dec ts_x
        bpl .r
        lda #7
        sta ts_x
        ldx #0
-       lda TSCREEN + T_SCROLL_ROW * 40 + 1,x
        sta TSCREEN + T_SCROLL_ROW * 40,x
        inx
        cpx #39
        bne -
        lda ts_pos
        clc
        adc #<scroll_text
        sta ptr0
        lda ts_pos + 1
        adc #>scroll_text
        sta ptr0 + 1
        ldy #0
        lda (ptr0),y
        bne +
        sty ts_pos
        sty ts_pos + 1
        lda #BLANK
+       sta TSCREEN + T_SCROLL_ROW * 40 + 39
        inc ts_pos
        bne .r
        inc ts_pos + 1
.r      rts

; ------------------------------------------------------------------- IRQs
!zone t_top
t_top
        +irq_enter
        lda #D018_TITLE
        sta $d018
        lda #D016_LOGO
        sta $d016
        lda #BLACK
        sta $d021
        lda tl_d022
        sta $d022
        lda tl_d023
        sta $d023
        ldx #7
        ldy #14
        lda #0
        sta tmp_d010
-       lda ts_y,x
        sta $d001,y
        lda ts_xl,x
        sta $d000,y
        lda ts_xh,x
        lsr
        rol tmp_d010
        lda ts_col,x
        sta $d027,x
        dey
        dey
        dex
        bpl -
        lda tmp_d010
        sta $d010
        lda #$ff
        sta $d015
        +next_irq LOGO_LINE0 - 4, t_logo
        +irq_leave

; Per line T: colour and XSCROLL from the tables. A normal line is written
; right as it starts (left border, before the first logo pixel); a bad line
; already in the right border of the line before (the CPU is stopped at its
; start). Unrolled so the timing is fixed. BADNOPS was set by trying.
BADNOPS = 17
!macro rline .t, .bar, .d016 {
        lda .bar
        ldx .d016
        !if (.t & 7) = 3 {
                !for n, 1, BADNOPS { nop }
                sta $d021
                stx $d016               ; after both right border compares
        } else {
                ldy #.t
-               cpy $d012
                bne -
                sta $d021
                stx $d016
        }
}

!zone t_logo
t_logo
        +irq_enter
        ldy #LOGO_LINE0         ; sync to the start of the line before
-       cpy $d012
        bne -
        nop
        nop
        nop
        nop
!for i, 0, LOGO_LINES - 1 {
        +rline LOGO_LINE0 + 1 + i, tbar + i, tglitch + i
}
        ldy #LOGO_LINE0 + LOGO_LINES + 1
-       cpy $d012
        bne -
        lda #BLACK              ; below the logo: hires, black, steady
        sta $d021
        lda #$08
        sta $d016
        +next_irq T_SCROLL_LINE0 - 3, t_scroll
        +irq_leave

!zone t_scroll
t_scroll
        +irq_enter
        ldy #T_SCROLL_LINE0
-       cpy $d012
        bne -
        nop
        nop
        nop
        nop
!for i, 0, 7 {
        +rline T_SCROLL_LINE0 + 1 + i, tsbar + i, ts_x
}
        +next_irq 252, t_bottom
        +irq_leave

!zone t_bottom
t_bottom
        +irq_enter
        lda #BLACK
        sta $d021
        lda #$08
        sta $d016
        inc frame
        bne +
        inc frame_hi
+       jsr sound_frame
        +next_irq 20, t_top
        +irq_leave

; ------------------------------------------------------------------ data
!zone bar_grad
bar_grad
bar_grad
        !byte 6, 6, 11, 4, 14, 14, 3, 13, 1, 1, 13, 3, 14, 4, 11, 6
        !byte 9, 2, 8, 10, 15, 7, 1, 1, 7, 15, 10, 8, 2, 9, 0, 0
        !byte 11, 4, 4, 14, 14, 15, 1, 1, 15, 14, 14, 4, 4, 11, 11, 0
        !byte 2, 10, 10, 7, 7, 1, 1, 13, 13, 5, 5, 3, 3, 14, 6, 0
scroll_grad
        !byte 6, 14, 3, 13, 1, 13, 3, 14, 4, 10, 7, 1, 7, 10, 8, 2
fire_cols
        !byte 1, 1, 7, 7, 15, 15, 10, 10, 8, 8, 10, 10, 15, 15, 7, 7
glitch_cols
        !byte 1, 1, 3, 13, 7, 10, 2, 4, 14, 1, 12, 15, 5, 3, 1, 8
title_type
        !byte 2, 1, 0, 1
t_texts
        !scr "press fire to play"
        !byte $ff
t_texts2
        !scr "high score"
        !byte $ff
t_texts3
        !scr "@ 2026 tangowerk"
        !byte $ff
scroll_text
        !scr "        glitchfall ... a fixed shooter for the commodore 64 "
        !scr "... joystick in port 2 or 1 ... the swarm drops out of the "
        !scr "glitch, takes its place and dives at you ... wardens need "
        !scr "two hits ... shoot a falling chip for double fire ... "
        !scr "extra ships at 20000 and every 70000 ... every fourth wave "
        !scr "is a bonus round: no shots, just aim ... "
        !scr "code, graphics and sound by tangowerk, mit licence ... "
        !scr "greetings to everyone who still feels the bad lines ...      ", 0
logo_bin
        !binary "gen/logoscreen.bin"
