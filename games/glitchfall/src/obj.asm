; GLITCHFALL – objects (one per virtual sprite slot) and small helpers
;
; Positions are pixels in sprite coordinates with a fraction: x = o_xh:o_xl
; (signed) . o_xf, y = o_yh:o_yl . o_yf (o_yh ≠ 0: above or below the screen).
; Velocities are 8.8 pixels per frame: o_vx (signed integer part) . o_vxf.

T_FREE  = 0
T_PSHOT = 1
T_ESHOT = 2
T_FLY   = 3
T_EXPL  = 4
T_CHIP  = 5

; Move object X by its velocity.
!zone obj_move
obj_move
        lda o_xf,x
        clc
        adc o_vxf,x
        sta o_xf,x
        lda o_vx,x
        bmi .xneg
        adc o_xl,x
        sta o_xl,x
        bcc .y
        inc o_xh,x
        bcs .y
.xneg   adc o_xl,x
        sta o_xl,x
        bcs .y
        dec o_xh,x
.y      lda o_yf,x
        clc
        adc o_vyf,x
        sta o_yf,x
        lda o_vy,x
        bmi .yneg
        adc o_yl,x
        sta o_yl,x
        bcc +
        inc o_yh,x
+       rts
.yneg   adc o_yl,x
        sta o_yl,x
        bcs +
        dec o_yh,x
+       rts

; Velocity of object X from A in 1/16 px per frame (signed): x / y.
!zone set_vx16
set_vx16
        jsr v16
        sta o_vx,x
        tya
        sta o_vxf,x
        rts
!zone set_vy16
set_vy16
        jsr v16
        sta o_vy,x
        tya
        sta o_vyf,x
        rts
; A (1/16, signed) → A integer part, Y fraction.
!zone v16
v16
        pha
        asl
        asl
        asl
        asl
        tay
        pla
        cmp #$80
        ror
        cmp #$80
        ror
        cmp #$80
        ror
        cmp #$80
        ror
        rts

; Pixel position of object X: tmp0/tmp1 = x, tmp2 = y. Carry set (tmp2 = $ff)
; when y is above or below the screen.
!zone obj_pixel
obj_pixel
        lda o_xl,x
        sta tmp0
        lda o_xh,x
        sta tmp1
        lda o_yh,x
        bne .off
        lda o_yl,x
        sta tmp2
        clc
        rts
.off    lda #$ff
        sta tmp2
        sec
        rts

; Show object X as its virtual sprite at its position, pointer o_ptr, colour
; o_col. Also caches the pixel position for the collision tests (c_y = $ff:
; off the screen).
!zone obj_show
obj_show
        lda o_xl,x
        sta c_xl,x              ; = v_xl
        lda o_xh,x
        sta c_xh,x              ; = v_xh
        cmp #2
        bcs .hide
        lda o_yh,x
        bne .hide
        lda o_yl,x
        sta c_y,x
        cmp #12
        bcc .vhide
        cmp #SPR_YMAX + 1
        bcs .vhide
        sta v_y,x
        rts
.hide   lda #$ff
        sta c_y,x
.vhide  lda #$ff
        sta v_y,x
        rts

; Free object slot in [Y, Y+A) → X, carry clear; carry set when none.
!zone obj_alloc
obj_alloc
        sta tmp5
        tya
        clc
        adc tmp5
        sta tmp5
        tya
        tax
-       lda o_type,x
        beq +
        inx
        cpx tmp5
        bne -
        sec
        rts
+       clc
        rts

; 16-bit xorshift; A = random byte, X and Y kept.
!zone rand
rand
        lda rnd_hi
        lsr
        lda rnd_lo
        ror
        eor rnd_hi
        sta rnd_hi
        ror
        eor rnd_lo
        sta rnd_lo
        eor rnd_hi
        sta rnd_hi
        rts
