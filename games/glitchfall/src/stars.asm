; GLITCHFALL – three-layer char starfield
;
; Star i owns char CH_STAR+i and sets one pixel in it; the char moves to the
; next cell every 8 lines. Stars never cover anything: an occupied cell hides
; the star until it moves on. The playfield's XSCROLL is compensated, so the
; stars stay put while the formation sways.
;   layer 0: blue, slow
;   layer 1: purple, medium
;   layer 2: white, fast

!zone stars_init
stars_init
        ldx #NSTARS - 1
-       stx tmp0
        jsr rand
        cmp #PF_ROWS * 8        ; 0..175: the slow layers skip the wrap check
        bcc +
        sbc #PF_ROWS * 8
+       sta st_yh,x
        jsr star_new_x
        ldx tmp0
        txa
        and #3
        cmp #3
        bne +
        lda #1                  ; layers 0,1,2,1 → more mid stars
+       sta st_layer,x
        tay
        lda layer_spdl,y
        sta st_spdl,x
        lda layer_spdh,y
        sta st_spdh,x
        lda #0
        sta st_cellh,x          ; not drawn
        sta st_yl,x
        sta st_row,x
        dex
        bpl -
        ; star chars empty
        lda #0
        ldx #NSTARS * 8 - 1
-       sta CHARSET + CH_STAR * 8,x
        dex
        bpl -
        rts

; New random column for star X (pixel 8..311 in screen coordinates).
!zone star_new_x
star_new_x
        jsr rand
        sta st_xl,x
        lda #0
        sta st_xh,x
        jsr rand
        and #63
        clc
        adc #8
        adc st_xl,x
        sta st_xl,x
        bcc +
        inc st_xh,x
+       rts

; Yh is the pixel row 0..175 of the playfield. Per star the char cell it is
; drawn in (st_celll/h, 0 = not drawn), its column/row there (st_col, st_crow)
; and the pixel row inside the char (st_row).
; All stars of a layer move together: per frame and layer a whole-pixel step
; (ly_dy) from a fractional accumulator, so a star that does not move this
; frame costs almost nothing. An XSCROLL step only shifts the star's pixel
; byte (the playfield moved, the star stays); a new pixel row inside the same
; char only moves that byte. Leaving the char takes the full path.
!zone stars_move
stars_move
        lda xs_pf
        sec
        sbc st_lastxs
        and #7
        sta st_dxs              ; 0 still, 1 playfield right, 7 left
        lda xs_pf
        sta st_lastxs
        ; per-layer steps
        ldy #2
-       lda ly_acc,y
        clc
        adc layer_spdl,y
        sta ly_acc,y
        lda layer_spdh,y
        adc #0
        sta ly_dy,y
        dey
        bpl -
        ; load shedding: a frame that starts late (the last one overran)
        ; keeps the stars still (XSCROLL compensation only)
        lda $d011
        bmi .hi
        lda $d012
        cmp #LINE_BOTTOM
        bcs .ontime
        bcc .late
.hi     lda $d012
        cmp #20                 ; up to line 275: on time
        bcc .ontime
.late   lda #0
        sta ly_dy
        sta ly_dy + 1
        sta ly_dy + 2
.ontime ldx #NSTARS - 1
.star   lda st_cellh,x
        bne .shown
        ; hidden (cell occupied): move, retry on a new char row or every
        ; 8 frames
        ldy st_layer,x
        lda ly_dy,y
        beq +
        clc
        adc st_yh,x
        cmp #PF_ROWS * 8
        bcs .wrap
        sta st_yh,x
+       lda st_yh,x
        lsr
        lsr
        lsr
        cmp st_crow,x
        bne .tofull
        txa
        eor frame
        and #7
        bne .nx
.tofull jmp .full
.nx     jmp .next
.wrap   sbc #PF_ROWS * 8
        sta st_yh,x
        jsr star_new_x
        jmp .full
.shown  lda st_dxs              ; XSCROLL step: shift the pixel inside its char
        beq .ym
        ldy st_off,x
        cmp #1
        bne .right
        tya
        ora st_row,x
        tay
        lda CHARSET + CH_STAR * 8,y
        asl                     ; playfield right → star one pixel left in it
        bcs .full
        sta CHARSET + CH_STAR * 8,y
        jmp .ym
.right  tya
        ora st_row,x
        tay
        lda CHARSET + CH_STAR * 8,y
        lsr
        bcs .full
        sta CHARSET + CH_STAR * 8,y
.ym     ldy st_layer,x
        lda ly_dy,y
        beq .next
        clc
        adc st_yh,x
        cmp #PF_ROWS * 8
        bcs .wrap
        sta st_yh,x
        lsr
        lsr
        lsr
        cmp st_crow,x
        bne .full
        ; same char: move the byte to the new pixel row
        lda st_off,x
        ora st_row,x
        tay
        lda CHARSET + CH_STAR * 8,y
        sta tmp4
        lda #0
        sta CHARSET + CH_STAR * 8,y
        lda st_yh,x
        and #7
        sta st_row,x
        ora st_off,x
        tay
        lda tmp4
        sta CHARSET + CH_STAR * 8,y
.next   dex
        bmi +
        jmp .star
+       rts
.full   lda st_off,x
        sta tmp2
        ; pixel x on the screen = x − XSCROLL; column, bit
        lda st_xl,x
        sec
        sbc xs_pf
        sta tmp1
        lda st_xh,x
        sbc #0
        lsr
        lda tmp1
        ror
        lsr
        lsr
        sta tmp4                ; column
        lda st_yh,x
        lsr
        lsr
        lsr
        sta tmp5                ; row
        ; clear the old pixel row byte
        lda tmp2
        ora st_row,x
        tay
        lda #0
        sta CHARSET + CH_STAR * 8,y
        lda st_yh,x
        and #7
        sta st_row,x
        ; same cell, still showing this star? then only the pixel
        lda st_cellh,x
        beq .cell
        lda tmp4
        cmp st_col,x
        bne .cell
        lda tmp5
        cmp st_crow,x
        bne .cell
        lda st_celll,x
        sta ptr0
        lda st_cellh,x
        sta ptr0 + 1
        ldy #0
        txa
        clc
        adc #CH_STAR
        cmp (ptr0),y
        beq .pixel
        lda #0                  ; overwritten (formation, banner): try again later
        sta st_cellh,x
        jmp .next
.cell   ; another cell: give the old one back if it still shows this star
        lda st_cellh,x
        beq .draw
        sta ptr1 + 1
        lda st_celll,x
        sta ptr1
        ldy #0
        txa
        clc
        adc #CH_STAR
        cmp (ptr1),y
        bne .draw
        lda #BLANK
        sta (ptr1),y
.draw   lda #0
        sta st_cellh,x
        ldy tmp5
        lda row_lo,y
        clc
        adc tmp4
        sta ptr0
        lda row_hi,y
        adc #0
        sta ptr0 + 1
        ldy #0
        lda tmp5
        sta st_crow,x           ; also while hidden (retry check)
        lda (ptr0),y
        cmp #BLANK
        beq +
        jmp .next               ; occupied: hidden until it moves on
+       txa
        clc
        adc #CH_STAR
        sta (ptr0),y
        lda ptr0
        sta st_celll,x
        lda ptr0 + 1
        sta st_cellh,x
        lda tmp4
        sta st_col,x
        lda tmp5
        sta st_crow,x
        lda ptr0 + 1            ; colour RAM
        clc
        adc #>COLOFF
        sta ptr0 + 1
        ldy st_layer,x
        lda layer_col,y
        ldy #0
        sta (ptr0),y
.pixel  lda tmp1
        and #7
        tay
        lda hibit,y
        pha
        lda tmp2
        ora st_row,x
        tay
        pla
        sta CHARSET + CH_STAR * 8,y
        jmp .next

!zone st_off
st_off  !for i, 0, NSTARS - 1 { !byte i * 8 }
!zone hibit
hibit   !byte $80,$40,$20,$10,$08,$04,$02,$01
!zone layer_spdl
layer_spdl !byte $40,$c0,$80
!zone layer_spdh
layer_spdh !byte $00,$00,$01
!zone layer_col
layer_col  !byte BLUE,PURPLE,WHITE

; Screen row addresses.
!zone row_lo
row_lo
!for r, 0, 24 { !byte <(SCREEN + r * 40) }
!zone row_hi
row_hi
!for r, 0, 24 { !byte >(SCREEN + r * 40) }
