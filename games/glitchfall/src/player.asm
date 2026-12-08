; GLITCHFALL – the player's ship and shots

SHIP_Y    = 196                 ; sprite Y of the ship
SHIP_XMIN = 32
SHIP_XMAX = 312
SHIP_SPD  = 2
FIRE_GAP  = 7                   ; frames between shots while fire is held

!zone player_init
player_init
        lda #<176
        sta ship_x
        lda #>176
        sta ship_x + 1
        lda #0
        sta fire_cool
        sta ship_dead
        rts

; Joystick in port 2 or 1 → joy (active high), joy_new = newly pressed.
!zone read_joy
read_joy
        lda joy
        sta joy_old
        lda $dc00
        and $dc01
        eor #$ff
        and #$1f
        sta joy
        lda joy_old
        eor #$ff
        and joy
        sta joy_new
        rts

!zone player_update
player_update
        lda ship_dead
        beq +
        lda #$ff
        sta v_y + V_PLAYER
        rts
+       ; left / right
        lda joy
        and #4
        beq +
        lda ship_x
        sec
        sbc #SHIP_SPD
        sta ship_x
        bcs +
        dec ship_x + 1
+       lda joy
        and #8
        beq +
        lda ship_x
        clc
        adc #SHIP_SPD
        sta ship_x
        bcc +
        inc ship_x + 1
+       ; clamp
        lda ship_x + 1
        bne .right
        lda ship_x
        cmp #SHIP_XMIN
        bcs .ok
        lda #SHIP_XMIN
        sta ship_x
        bne .ok
.right  lda ship_x
        cmp #<SHIP_XMAX
        bcc .ok
        lda #<SHIP_XMAX
        sta ship_x
.ok     ; fire
        lda fire_cool
        beq +
        dec fire_cool
+       lda joy_new
        and #$10
        bne .shoot
        lda joy
        and #$10
        beq .show
        lda fire_cool
        bne .show
.shoot  jsr player_fire
.show   lda #SHIP_Y
        sta v_y + V_PLAYER
        lda ship_x
        sta v_xl + V_PLAYER
        lda ship_x + 1
        sta v_xh + V_PLAYER
        lda frame
        lsr
        lsr
        and #1
        clc
        adc #SPR0 + SPR_SHIP0
        sta v_ptr + V_PLAYER
        lda #LBLUE
        sta v_col + V_PLAYER
        rts

; One shot (two with the dual chip), if a slot is free.
!zone player_fire
player_fire
        lda #FIRE_GAP
        sta fire_cool
        ldy #V_PSHOT
        lda #2
        ldx dual
        beq +
        lda #N_PSHOT
+       jsr obj_alloc
        bcs .none
        lda #0
        ldy dual
        beq +
        lda #<-5
+       jsr shot_at
        lda dual
        beq +
        ldy #V_PSHOT
        lda #N_PSHOT
        jsr obj_alloc
        bcs .none
        lda #5
        jsr shot_at
+       jsr sfx_shot
.none   rts

; Start player shot X at ship x + 1 + A (signed), y = SHIP_Y - 6.
!zone shot_at
shot_at
        clc
        adc #1                  ; shot pixel (sprite x + 11) over the ship's centre
        sta tmp0
        lda #0
        ldy tmp0
        bpl +
        lda #$ff
+       sta tmp1
        lda ship_x
        clc
        adc tmp0
        sta tmp0
        lda ship_x + 1
        adc tmp1
        sta tmp1
        lda tmp0
        sta o_xl,x
        lda tmp1
        sta o_xh,x
        lda #SHIP_Y - 6
        sta o_yl,x
        lda #0
        sta o_yh,x
        sta o_vx,x
        sta o_vxf,x
        sta o_vyf,x
        lda #<-7                ; 7 px per frame
        sta o_vy,x
        lda #T_PSHOT
        sta o_type,x
        lda #SPR0 + SPR_PSHOT
        sta o_ptr,x
        lda #YELLOW
        sta o_col,x
        rts

!zone shots_update
shots_update
        ldx #V_PSHOT
.loop   lda o_type,x
        beq .hide
        jsr obj_move
        lda o_yh,x              ; above the top (y < 20 px): gone
        bne .kill
        lda o_yl,x
        cmp #20
        bcc .kill
        jsr obj_show
        jmp .next
.kill   lda #T_FREE
        sta o_type,x
.hide   lda #$ff
        sta v_y,x
        sta c_y,x
.next   inx
        cpx #V_PSHOT + N_PSHOT
        bne .loop
        rts
