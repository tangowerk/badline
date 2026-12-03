; badline display test program (M13 S3a) – MIT, part of badline.
; Build: acme -f cbm -o displaytest.prg displaytest.asm
;
; Scenes (host-controlled, also usable standalone after RUN):
;   1 motion: 16 px stripe field scrolled by XSCROLL + charset swap, a tall sprite
;     moving right, a full-width sprite band bouncing up and down.
;   2 brightness: grey steps and a small square that toggles every frame (BFI prep).
;   3 sound: steady 440 Hz triangle + a click every 50 frames.
; Rows 23-24 belong to the host (status text as screen codes); the program never
; writes them after the start.
;
; Control bytes (the host pokes them, the program reads them once per frame):
;   $033c scene 1-3, $033d sprite speed (px/frame, 0-7), $033e scroll speed
;   (px/frame, 0-7), $033f frame counter (incremented by the program).
; All register updates happen in the lower border (raster $fa), the stripe
; scroll values in the empty row 1 – no tearing inside a C64 frame.

scene   = $033c
sspeed  = $033d
xspeed  = $033e
frames  = $033f

irqn    = $02           ; next IRQ: 0 = $3c, 1 = $e4, 2 = $fa
cur     = $03           ; scene currently set up
off     = $04           ; stripe offset 0-15
d016v   = $05
d018v   = $06
sx      = $07           ; sprite 0 x (16 bit)
sxh     = $08
by      = $09           ; band y
bdir    = $0a           ; band direction: 0 down, 1 up
click   = $0b
flick   = $0c
ptr     = $fb           ; 2 bytes
ptr2    = $fd           ; 2 bytes

screen  = $0400
cset_a  = $2000
cset_b  = $2800
sprdata = $0e00         ; block 56
pat_l   = $60           ; stripe chars (graphics codes, redefined)
pat_r   = $61

        * = $0801
        !word basic_end, 10
        !byte $9e
        !text "2061"
        !byte 0
basic_end
        !word 0

start   sei
        lda #$7f
        sta $dc0d
        sta $dd0d
        lda $dc0d
        lda $dd0d
        ; Copy the character ROM into both RAM charsets.
        lda #$33
        sta $01
        ldx #0
-       !for p, 0, 7 {
        lda $d000 + p * $100, x
        sta cset_a + p * $100, x
        sta cset_b + p * $100, x
        }
        inx
        bne -
        lda #$35
        sta $01
        ; Stripe pattern, 16 px period: 6 on, 2 off, 2 on, 6 off.
        ; Charset B holds the same field shifted by 8 px (halves swapped).
        ldx #7
-       lda #%11111100
        sta cset_a + pat_l * 8, x
        sta cset_b + pat_r * 8, x
        lda #%11000000
        sta cset_a + pat_r * 8, x
        sta cset_b + pat_l * 8, x
        lda #$ff
        sta sprdata, x
        sta sprdata + 8, x
        sta sprdata + 16, x
        sta sprdata + 24, x
        sta sprdata + 32, x
        sta sprdata + 40, x
        sta sprdata + 48, x
        sta sprdata + 56, x
        dex
        bpl -
        ; Vectors (KERNAL banked out).
        lda #<irq
        sta $fffe
        lda #>irq
        sta $ffff
        lda #<nmi
        sta $fffa
        lda #>nmi
        sta $fffb
        ; Defaults when the host did not set anything sensible.
        lda scene
        beq +
        cmp #4
        bcc ++
+       lda #1
        sta scene
        lda #2
        sta sspeed
        lda #1
        sta xspeed
++      lda #0
        sta cur
        sta off
        sta bdir
        sta click
        sta flick
        sta irqn
        sta $d020
        sta $d021
        lda #$08
        sta d016v
        sta $d016
        lda #$18
        sta d018v
        sta $d018
        ; Clear the whole screen once (rows 23-24 white for the host's text).
        ldx #0
-       lda #$20
        sta screen, x
        sta screen + $100, x
        sta screen + $200, x
        sta screen + $2e8, x
        lda #1
        sta $d800, x
        sta $d900, x
        sta $da00, x
        sta $dae8, x
        inx
        bne -
        ; SID silent.
        ldx #$18
        lda #0
-       sta $d400, x
        dex
        bpl -
        lda #$1b
        sta $d011
        lda #$3c
        sta $d012
        lda #1
        sta $d01a
        sta $d019
        cli
main    jmp main

nmi     rti

irq     pha
        txa
        pha
        tya
        pha
        lda #$ff
        sta $d019
        ldx irqn
        beq irq_top
        dex
        beq irq_text
        jsr frame
        lda #0
        ldx #$3c
        bne irq_out
irq_top lda cur
        cmp #1
        bne +
        lda d016v
        sta $d016
        lda d018v
        sta $d018
+       lda #1
        ldx #$e4
        bne irq_out
irq_text
        lda #$08
        sta $d016
        lda #$18
        sta $d018
        lda #2
        ldx #$fa
irq_out sta irqn
        stx $d012
        pla
        tay
        pla
        tax
        pla
        rti

; ---- once per frame, lower border ----
frame   inc frames
        lda scene
        beq +
        cmp #4
        bcs +
        cmp cur
        beq +
        jsr setup
+       lda cur
        cmp #1
        bne +
        jmp motion
+       cmp #2
        bne +
        jmp bright
+       jmp sound

motion  ; Stripe offset → XSCROLL + charset for the next frame.
        lda xspeed
        and #7
        clc
        adc off
        and #15
        sta off
        tax
        and #7          ; 38 columns: hides the XSCROLL gap at the left edge
        sta d016v
        lda #$18
        cpx #8
        bcc +
        lda #$1a
+       sta d018v
        ; Sprite 0 moves right, wraps at x = 360 (inside the border).
        lda sspeed
        and #7
        clc
        adc sx
        sta sx
        lda sxh
        adc #0
        sta sxh
        beq ++
        lda sx
        cmp #<360
        bcc ++
        sbc #<360
        sta sx
        lda #0
        sta sxh
++      lda sx
        sta $d000
        lda sxh
        and #1
        ora #%11000000
        sta $d010
        ; Band bounces between y = $50 and $c8.
        lda bdir
        bne +
        inc by
        lda by
        cmp #$c8
        bcc ++
        inc bdir
        bne ++
+       dec by
        lda by
        cmp #$51
        bcs ++
        dec bdir
++      lda by
        ldx #12
-       sta $d003, x
        dex
        dex
        bpl -
        rts

bright  ; The square at rows 19-20, columns 36-37 toggles every frame.
        lda flick
        eor #1
        sta flick
        ldx #0
        cmp #0
        beq +
        ldx #1
+       stx $d800 + 19 * 40 + 36
        stx $d800 + 19 * 40 + 37
        stx $d800 + 20 * 40 + 36
        stx $d800 + 20 * 40 + 37
        rts

sound   inc click
        lda click
        cmp #1
        bne +
        lda #$80
        sta $d40b
        rts
+       cmp #50
        bcc +
        lda #0
        sta click
        lda #$81
        sta $d40b
+       rts

; ---- scene setup (rows 0-22) ----
setup   sta cur
        lda #0
        sta $d021
        sta $d015
        sta $d418
        sta $d404
        sta $d40b
        lda #$08
        sta d016v
        lda #$18
        sta d018v
        ; Clear rows 0-22.
        lda #<screen
        sta ptr
        lda #>screen
        sta ptr + 1
        lda #<$d800
        sta ptr2
        lda #>$d800
        sta ptr2 + 1
        ldx #23
--      ldy #39
-       lda #$20
        sta (ptr), y
        lda #1
        sta (ptr2), y
        dey
        bpl -
        jsr next_row
        dex
        bne --
        ; Title.
        ldx #0
-       lda title, x
        beq +
        sta screen, x
        inx
        bne -
+       lda cur
        ora #$30
        sta screen + 28
        lda cur
        cmp #1
        bne +
        jmp set_motion
+       cmp #2
        bne +
        jmp set_bright
+       jmp set_sound

next_row
        lda ptr
        clc
        adc #40
        sta ptr
        sta ptr2
        bcc +
        inc ptr + 1
        inc ptr2 + 1
+       rts

set_motion
        ldx #0
-       lda motion_t, x
        beq +
        sta screen + 31, x
        inx
        bne -
+       ; Rows 2-21: pat_l pat_r pairs, white on black.
        lda #<(screen + 80)
        sta ptr
        sta ptr2
        lda #>(screen + 80)
        sta ptr + 1
        lda #>($d800 + 80)
        sta ptr2 + 1
        ldx #20
--      ldy #39
-       lda #pat_r
        sta (ptr), y
        dey
        lda #pat_l
        sta (ptr), y
        dey
        bpl -
        jsr next_row
        dex
        bne --
        ; Sprites: 0 red, Y-expanded; 1-7 light blue band, X-expanded.
        ldx #7
-       lda #sprdata / 64
        sta screen + $3f8, x
        lda #14
        sta $d027, x
        dex
        bpl -
        lda #2
        sta $d027
        lda #$90
        sta $d001
        lda #1
        sta $d017
        lda #%11111110
        sta $d01d
        lda #0
        sta $d01b
        sta $d01c
        sta sx
        sta sxh
        ldx #12
        ldy #6
-       lda band_x, y
        sta $d002, x
        dex
        dex
        dey
        bpl -
        lda #$50
        sta by
        lda #0
        sta bdir
        lda #$ff
        sta $d015
        rts

set_bright
        lda #6          ; blue background: the black step stays visible
        sta $d021
        ldx #0
-       lda bright_t, x
        beq +
        sta screen + 31, x
        inx
        bne -
+       ; Rows 2-17: five steps black → white (8 columns each, reverse spaces).
        lda #<(screen + 80)
        sta ptr
        sta ptr2
        lda #>(screen + 80)
        sta ptr + 1
        lda #>($d800 + 80)
        sta ptr2 + 1
        ldx #16
--      ldy #39
-       lda #$a0
        sta (ptr), y
        tya
        lsr
        lsr
        lsr
        sty $0f
        tay
        lda steps, y
        ldy $0f
        sta (ptr2), y
        dey
        bpl -
        jsr next_row
        dex
        bne --
        ; The flicker square.
        lda #$a0
        sta screen + 19 * 40 + 36
        sta screen + 19 * 40 + 37
        sta screen + 20 * 40 + 36
        sta screen + 20 * 40 + 37
        rts

set_sound
        ldx #0
-       lda sound_t, x
        beq +
        sta screen + 31, x
        inx
        bne -
+       ldx #0
-       lda sound_l, x
        beq +
        sta screen + 10 * 40 + 4, x
        inx
        bne -
+       ; Voice 1: 440 Hz triangle, sustain 15. Voice 2: noise click.
        lda #<7493
        sta $d400
        lda #>7493
        sta $d401
        lda #$00
        sta $d405
        lda #$f0
        sta $d406
        lda #$11
        sta $d404
        lda #$00
        sta $d407
        lda #$40
        sta $d408
        lda #$00
        sta $d40c
        sta $d40d
        lda #49
        sta click
        lda #$0f
        sta $d418
        rts

band_x  !byte 24, 72, 120, 168, 216, 8, 56
steps   !byte 0, 11, 12, 15, 1
!ct scr
title   !text "badline display test  scene ", 0
motion_t !text "motion", 0
bright_t !text "bright", 0
sound_t !text "sound", 0
sound_l !text "440 hz tone, click every second", 0
