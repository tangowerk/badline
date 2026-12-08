; GLITCHFALL – the formation, flying enemies, waves and collisions
; MIT licence, see ../LICENSE
;
; Formation: 4 rows (4 wardens, 8 moths, 2 × 8 mites) of 2×2 multicolour
; chars that sway left/right with the playfield's XSCROLL plus a coarse redraw
; every 8 px. An enemy that leaves its slot (entry, dive) is a sprite object
; (V_FLY..) with a rotation per 16th of a circle; the "up" rotation is the
; char picture pixel for pixel, so docking and launching are seamless.
;
; Object positions are sprite coordinates (12.4 fixed point); an enemy's 16×16
; box sits at sprite pixel (4, 2).

FX0      = 40                   ; screen x of column 0 at fx = 0
SLOT_X0  = 64                   ; sprite x of column 0's box at fx = 0
SLOT_Y0  = 67                   ; sprite y of row 0's box (char row 2)
SWAY_MAX = 56

FS_NONE  = 0                    ; slot empty
FS_HOME  = 1                    ; enemy in the formation (chars)
FS_DIVE  = 2                    ; out diving
FS_ENTER = 3                    ; still entering

ST_PATH  = 0
ST_HOME  = 1
ST_TRACK = 2
ST_EXIT  = 3

T_PEXPL  = 6

GS_READY = 0
GS_PLAY  = 1
GS_DEAD  = 2
GS_CLEAR = 3
GS_OVER  = 4

BANNER_ROW = 15

; --------------------------------------------------------------- formation
!zone form_init
form_init
        ldx #31
-       lda #FS_NONE
        sta f_state,x
        sta f_hits,x
        ldy slot_type,x
        jsr slot_look
        dex
        bpl -
        lda #28
        sta fx
        lda #0
        sta fxdir
        sta fxf
        lda #28 >> 3
        sta fcoarse
        rts

; Sway 0.5 px per frame; on a new coarse position erase and redraw.
!zone form_sway
form_sway
        lda fxf
        clc
        adc #$80
        sta fxf
        bcc .regs
        lda fxdir
        bne .left
        inc fx
        lda fx
        cmp #SWAY_MAX
        bcc .moved
        inc fxdir
        bne .moved
.left   dec fx
        bne .moved
        dec fxdir
.moved  lda fx
        lsr
        lsr
        lsr
        cmp fcoarse
        beq .regs
        bcc +
        sta fcoarse
        jsr form_right
        jmp .regs
+       sta fcoarse
        jsr form_left
.regs   lda fx
        and #7
        sta xs_pf
        ora #$10
        sta d016_pf
        rts

; A = 1 draw / 0 erase every docked slot.
!zone form_draw_all
form_draw_all
        sta tmp6
        ldx #31
-       lda f_state,x
        cmp #FS_HOME
        bne +
        lda tmp6
        jsr draw_slot
+       dex
        bpl -
        rts

; Draw (A ≠ 0) or erase (A = 0) slot X at the current coarse position.
; Keeps X; uses tmp6, tmp7, ptr0, ptr1.
!zone draw_slot
draw_slot
        sta tmp6
        lda slot_scr_lo,x
        clc
        adc fcoarse
        sta ptr0
        sta ptr1
        lda slot_scr_hi,x
        adc #0
        sta ptr0 + 1
        clc
        adc #>COLOFF
        sta ptr1 + 1
        lda tmp6
        beq .erase
        lda slot_colr,x
        sta tmp7
        lda slot_chr,x
        clc
        ldy #0
        sta (ptr0),y
        adc #1
        iny
        sta (ptr0),y
        adc #1
        ldy #40
        sta (ptr0),y
        adc #1
        iny
        sta (ptr0),y
        lda tmp7
        sta (ptr1),y
        dey
        sta (ptr1),y
        ldy #0
        sta (ptr1),y
        iny
        sta (ptr1),y
        rts
.erase  lda #BLANK
        ldy #0
        sta (ptr0),y
        iny
        sta (ptr0),y
        ldy #40
        sta (ptr0),y
        iny
        sta (ptr0),y
        rts

; Chars and colour of slot X for type Y (3 = hit warden). Keeps X, Y.
!zone slot_look
slot_look
        lda type_col,y
        ora #8
        sta slot_colr,x
        tya
        asl
        asl
        adc #CH_ENEMY
        sta slot_chr,x
        rts

; The formation moved one char right / left (fcoarse already new): per
; docked slot the new 2×2 chars and colours, and the column it left blank.
; Rows have fixed addresses, so each slot is plain absolute,Y stores.
!macro form_row .r, .blank {
        ldx #.r * 8 + 7
.slot   lda f_state,x
        cmp #FS_HOME
        bne .skip
        lda col3,x
        clc
        adc fcoarse
        tay
        lda #BLANK
        sta SCREEN + (2 + 3 * .r) * 40 + FX0 / 8 + .blank,y
        sta SCREEN + (3 + 3 * .r) * 40 + FX0 / 8 + .blank,y
        lda slot_chr,x
        sta SCREEN + (2 + 3 * .r) * 40 + FX0 / 8,y
        adc #1
        sta SCREEN + (2 + 3 * .r) * 40 + FX0 / 8 + 1,y
        adc #1
        sta SCREEN + (3 + 3 * .r) * 40 + FX0 / 8,y
        adc #1
        sta SCREEN + (3 + 3 * .r) * 40 + FX0 / 8 + 1,y
        lda slot_colr,x
        sta COLRAM + (2 + 3 * .r) * 40 + FX0 / 8,y
        sta COLRAM + (2 + 3 * .r) * 40 + FX0 / 8 + 1,y
        sta COLRAM + (3 + 3 * .r) * 40 + FX0 / 8,y
        sta COLRAM + (3 + 3 * .r) * 40 + FX0 / 8 + 1,y
.skip   dex
        cpx #.r * 8
        bpl .slot
}

!zone form_right
form_right
        +form_row 0, -1
        +form_row 1, -1
        +form_row 2, -1
        +form_row 3, -1
        rts

!zone form_left
form_left
        +form_row 0, 2
        +form_row 1, 2
        +form_row 2, 2
        +form_row 3, 2
        rts

; Two animation frames, switched every 16 frames (chars of all 4 types).
!zone form_anim
form_anim
        lda frame
        and #15
        bne .r
        lda anim_frame
        eor #1
        sta anim_frame
        beq +
        lda #32
+       tax
        ldy #0
-       lda enemyanim_bin,x
        sta CHARSET + CH_ENEMY * 8,y
        lda enemyanim_bin + 64,x
        sta CHARSET + CH_ENEMY * 8 + 32,y
        lda enemyanim_bin + 128,x
        sta CHARSET + CH_ENEMY * 8 + 64,y
        lda enemyanim_bin + 192,x
        sta CHARSET + CH_ENEMY * 8 + 96,y
        inx
        iny
        cpy #32
        bne -
.r      rts

; Sprite position of slot X's enemy: tmp0/tmp1 x, tmp2 y. Keeps X.
!zone slot_pos
slot_pos
        txa
        and #7
        tay
        lda col_x,y
        clc
        adc fx
        sta tmp0
        lda #0
        adc #0
        sta tmp1
        txa
        lsr
        lsr
        lsr
        tay
        lda row_y,y
        sta tmp2
        rts

; Object X to the sprite position tmp0/tmp1, tmp2 (fraction ½).
!zone set_pos
set_pos
        lda tmp0
        sta o_xl,x
        lda tmp1
        sta o_xh,x
        lda tmp2
        sta o_yl,x
        lda #0
        sta o_yh,x
        lda #$80
        sta o_xf,x
        sta o_yf,x
        rts

; ----------------------------------------------------------------- flyers
; Start flyer X on path A at the path's start (mirrored when e_mir = $80).
!zone path_start
path_start
        sta e_path
        asl
        tay
        lda path_x,y
        sta tmp0
        lda path_x + 1,y
        sta tmp1
        bit e_mir
        bpl +
        lda #<352
        sec
        sbc tmp0
        sta tmp0
        lda #>352
        sbc tmp1
        sta tmp1
+       ldy e_path
        lda path_y,y
        sta tmp2
        jsr set_pos
        lda e_path
        ; fall through
; Flyer X follows path A from where it is (mirrored when e_mir = $80).
!zone fly_launch
fly_launch
        tay
        lda path_lo,y
        sta o_pl,x
        lda path_hi,y
        sta o_ph,x
        lda path_speed,y
        sta o_spd,x
        lda path_angle,y
        bit e_mir
        bpl +
        eor #$ff
        clc
        adc #129                ; 128 - angle
+       sta o_ang,x
        lda #0
        sta o_angf,x
        sta o_cnt,x
        lda #ST_PATH
        sta o_state,x
        lda e_mir
        sta o_mir,x
        lda #T_FLY
        sta o_type,x
        jsr rand
        and #31
        adc #24
        sta o_timer,x
        rts

!zone flyers_update
flyers_update
        ldx #V_FLY
.loop   lda o_type,x
        cmp #T_FLY
        bne .hide
        jsr fly_update
        jmp .next
.hide   lda #$ff
        sta v_y,x
        sta c_y,x
.next   inx
        cpx #V_FLY + N_FLY
        bne .loop
        rts

; One frame of flyer X (keeps X).
!zone fly_update
fly_update
        lda o_state,x
        cmp #ST_HOME
        bne +
        jmp fly_home
+       cmp #ST_TRACK
        bne +
        jmp fly_track
+       cmp #ST_EXIT
        bne +
        jmp .move
+       lda o_cnt,x
        beq +
        jmp .turn
+
        ; next path step: frames, turn (1/16 angle units per frame)
        lda o_pl,x
        sta ptr2
        lda o_ph,x
        sta ptr2 + 1
        ldy #0
        lda (ptr2),y
        sta o_cnt,x
        iny
        lda (ptr2),y
        sta tmp0
        lda o_pl,x
        clc
        adc #2
        sta o_pl,x
        bcc +
        inc o_ph,x
+       lda o_cnt,x
        bne .seg
        lda tmp0                ; end code
        beq .home
        cmp #1
        beq .exit
        lda #ST_TRACK
        sta o_state,x
        jmp fly_track
.home   lda #ST_HOME
        sta o_state,x
        lda #0
        sta o_cnt,x
        jmp fly_home
.exit   lda #ST_EXIT
        sta o_state,x
        jmp .move
.seg    lda tmp0
        ldy o_mir,x
        bpl +
        eor #$ff
        clc
        adc #1
+       sta tmp0
        asl
        asl
        asl
        asl
        sta o_turn,x
        lda tmp0
        cmp #$80
        ror
        cmp #$80
        ror
        cmp #$80
        ror
        cmp #$80
        ror
        sta o_turnh,x
.turn   dec o_cnt,x
        lda o_angf,x
        clc
        adc o_turn,x
        sta o_angf,x
        lda o_ang,x
        adc o_turnh,x
        sta o_ang,x
.move   jsr fly_vel
        jsr obj_move
        lda o_state,x
        cmp #ST_EXIT
        bne +
        jsr off_screen
        bcc +
        jmp fly_gone
+       ; divers on their path may fire too
        lda o_slot,x
        bmi +
        tay
        lda f_state,y
        cmp #FS_DIVE
        bne +
        jsr fire_check
+       jmp fly_show

; Velocity of flyer X from its angle and speed (vy(a) = vx(a − 64)).
!zone fly_vel
fly_vel
        ldy o_spd,x
        lda speed_f_lo,y
        sta ptr2
        lda speed_f_hi,y
        sta ptr2 + 1
        lda speed_i_lo,y
        sta ptr3
        lda speed_i_hi,y
        sta ptr3 + 1
        ldy o_ang,x
        lda (ptr2),y
        sta o_vxf,x
        lda (ptr3),y
        sta o_vx,x
        tya
        sec
        sbc #64
        tay
        lda (ptr2),y
        sta o_vyf,x
        lda (ptr3),y
        sta o_vy,x
        rts

; Fly to the formation slot: steer while far, then glide in and dock.
!zone fly_home
fly_home
        ; far away: steer only every second frame (by object parity), twice
        ; as hard – the per-frame cost of a wave entry halves
        lda o_cnt,x             ; 1 = gliding in (every frame)
        bne .every
        txa
        eor frame
        and #1
        beq .every
        jsr obj_move
        jmp fly_show
.every  jsr obj_pixel
        bcc +
        lda #255
        sta tmp2
+       lda tmp0
        sta pxl
        lda tmp1
        sta pxh
        lda tmp2
        sta pyl
        stx e_fly
        lda o_slot,x
        tax
        jsr slot_pos
        ldx e_fly
        lda tmp0
        sec
        sbc pxl
        sta dxl
        lda tmp1
        sbc pxh
        sta dxh
        lda tmp2
        sec
        sbc pyl
        sta dyl
        lda #0
        sbc #0
        sta dyh
        ; near: |dx| < 16 and |dy| < 16
        lda dxl
        clc
        adc #16
        sta tmp3
        lda dxh
        adc #0
        bne .far
        lda tmp3
        cmp #32
        bcs .far
        lda dyl
        clc
        adc #16
        sta tmp3
        lda dyh
        adc #0
        bne .far
        lda tmp3
        cmp #32
        bcs .far
        ; glide: at most 2 px per axis and frame, turn upright
        lda #1
        sta o_cnt,x
        lda dxl
        jsr clamp2
        sta o_vx,x
        lda dyl
        jsr clamp2
        sta o_vy,x
        lda #0
        sta o_vxf,x
        sta o_vyf,x
        lda dxl
        clc
        adc #2
        cmp #5
        bcs .glide
        lda dyl
        clc
        adc #2
        cmp #5
        bcs .glide
        jmp dock
.glide  lda #192
        ldy #12
        jsr turn_to
        jsr obj_move
        jmp fly_show
.far    lda #0
        sta o_cnt,x
        jsr atan2
        ldy #12
        jsr turn_to
        jsr fly_vel
        jsr obj_move
        jmp fly_show

; A = signed pixel difference → at most ±2 px.
!zone clamp2
clamp2
        bmi .neg
        cmp #3
        bcc +
        lda #2
+       rts
.neg    cmp #$fe
        bcs +
        lda #$fe
+       rts

; Flyer X becomes chars in its slot.
!zone dock
dock
        ldy o_slot,x
        lda f_state,y
        cmp #FS_ENTER
        bne +
        dec incoming
+       lda #FS_HOME
        sta f_state,y
        stx e_fly
        tya
        tax
        lda #1
        jsr draw_slot
        ldx e_fly
        lda #T_FREE
        sta o_type,x
        lda #$ff
        sta v_y,x
        sta c_y,x
        rts

; Dive at the player; below the screen come back in from the top.
!zone fly_track
fly_track
        txa                     ; steering every second frame (parity)
        eor frame
        and #1
        beq +
        jsr obj_move
        jmp fly_show
+       jsr obj_pixel
        bcs .wrap
        lda tmp2
        cmp #246
        bcs .wrap
        cmp #188
        bcs .go
        lda ship_x
        sec
        sbc tmp0
        sta dxl
        lda ship_x + 1
        sbc tmp1
        sta dxh
        lda #<268
        sec
        sbc tmp2
        sta dyl
        lda #>268
        sbc #0
        sta dyh
        jsr atan2
        ldy #4
        jsr turn_to
.go     jsr fire_check
        lda #SPD_40
        sta o_spd,x
        jsr fly_vel
        jsr obj_move
        jmp fly_show
.wrap   lda o_slot,x
        bpl +
        jmp fly_gone            ; (bonus enemies never track)
+       lda #0
        sta o_yl,x
        sta o_yh,x
        lda #SPD_40
        sta o_spd,x
        lda #64
        sta o_ang,x
        lda #0
        sta o_cnt,x
        lda #ST_HOME
        sta o_state,x
        jmp fly_show

; Sprite pointer by direction, colour by type, then show.
!zone fly_show
fly_show
        lda o_ang,x
        clc
        adc #8
        lsr
        lsr
        lsr
        lsr
        sta tmp3
        ldy o_anim,x
        lda type_col,y
        sta o_col,x
        tya
        asl
        asl
        asl
        asl
        ora tmp3
        clc
        adc #SPR0 + SPR_ENEMY0_0
        sta o_ptr,x
        jmp obj_show

; Flyer X left the screen (bonus round) or is gone otherwise.
!zone fly_gone
fly_gone
        lda #T_FREE
        sta o_type,x
        lda #$ff
        sta v_y,x
        sta c_y,x
        dec alive
        rts

; Carry set when object X is outside the screen (pixel position).
!zone off_screen
off_screen
        jsr obj_pixel
        bcs .off
        lda tmp2
        cmp #240
        bcs .off
        lda tmp1
        beq .on
        cmp #2
        bcs .off
        lda tmp0
        cmp #350 - 256
        bcs .off
.on     clc
        rts
.off    sec
        rts

; Turn object X's angle towards A by at most Y units.
!zone turn_to
turn_to
        sty tmp7
        sec
        sbc o_ang,x
        bmi .neg
        cmp tmp7
        bcc .add
        lda tmp7
        jmp .add
.neg    eor #$ff
        clc
        adc #1
        cmp tmp7
        bcc +
        lda tmp7
+       eor #$ff
        clc
        adc #1
.add    clc
        adc o_ang,x
        sta o_ang,x
        rts

; Angle (0 = right, 64 = down) of the vector dx, dy (signed 16 bit). Keeps X.
!zone atan2
atan2
        lda #0
        sta tmp4
        lda dxh
        bpl +
        lda #0
        sec
        sbc dxl
        sta dxl
        lda #0
        sbc dxh
        sta dxh
        lda #$80
        sta tmp4
+       lda dyh
        bpl .scale
        lda #0
        sec
        sbc dyl
        sta dyl
        lda #0
        sbc dyh
        sta dyh
        lda tmp4
        ora #$40
        sta tmp4
.scale  lda dxh
        ora dyh
        beq +
        lsr dxh
        ror dxl
        lsr dyh
        ror dyl
        jmp .scale
+       lda dyl
        bne +
        lda #0
        beq .quad
+       ldy dxl
        bne +
        lda #64
        bne .quad
+       ldy dyl
        lda logtab,y
        ldy dxl
        sec
        sbc logtab,y
        tay
        lda atantab,y
.quad   bit tmp4
        bpl +
        eor #$ff
        clc
        adc #129
+       bit tmp4
        bvc +
        eor #$ff
        clc
        adc #1
+       rts

; ------------------------------------------------------------ enemy fire
; Diving flyer X (pixel position in tmp0-tmp2) fires now and then.
!zone fire_check
fire_check
        lda gstate
        cmp #GS_PLAY
        bne .r0
        lda bonus
        bne .r0
        dec o_timer,x
        beq +
.r0     rts
+
        jsr rand
        and #31
        clc
        adc fire_gap
        sta o_timer,x
        jsr obj_pixel
        bcs .r
        lda tmp2
        cmp #70
        bcc .r
        cmp #170
        bcs .r
        stx e_fly
        ldy #V_ESHOT
        lda eshot_max
        jsr obj_alloc
        bcs .none
        ; from the enemy's nose: sprite x + 1 (shot pixel at +11), y + 12
        lda tmp0
        clc
        adc #1
        sta tmp0
        bcc +
        inc tmp1
+       lda tmp2
        clc
        adc #12
        sta tmp2
        jsr set_pos
        ; vx = (ship x − x) / 2, at most ±24 (1.5 px per frame)
        lda ship_x
        sec
        sbc tmp0
        sta tmp3
        lda ship_x + 1
        sbc tmp1
        cmp #$80
        ror
        ror tmp3
        tay
        bmi .neg
        bne .pmax
        lda tmp3
        cmp #24
        bcc .set
.pmax   lda #24
        bne .set
.neg    cpy #$ff
        bne .nmax
        lda tmp3
        cmp #$e8
        bcs .set
.nmax   lda #$e8
.set    jsr set_vx16
        lda eshot_speed
        jsr set_vy16
        lda #T_ESHOT
        sta o_type,x
        lda #SPR0 + SPR_ESHOT
        sta o_ptr,x
        lda #LRED
        sta o_col,x
        jsr sfx_eshot
.none   ldx e_fly
.r      rts

!zone eshots_update
eshots_update
        ldx #V_ESHOT
.loop   lda o_type,x
        beq .hide
        jsr obj_move
        jsr off_screen
        bcs .kill
        lda tmp2
        cmp #214
        bcs .kill
        jsr obj_show
        jmp .next
.kill   lda #T_FREE
        sta o_type,x
.hide   lda #$ff
        sta v_y,x
        sta c_y,x
.next   inx
        cpx #V_ESHOT + N_ESHOT
        bne .loop
        rts

; ------------------------------------------------------------------ dives
!zone dive_update
dive_update
        lda bonus
        bne .r
        lda spawn_group
        cmp #5
        bcc .r
        lda incoming
        bne .r
        lda ship_dead
        bne .r
        dec dive_timer
        bne .r
        jsr rand
        and #31
        clc
        adc dive_base
        ldy alive
        cpy #9
        bcs +
        lsr                     ; few left: dive twice as often
+       sta dive_timer
        ; enough divers out?
        ldy #0
        ldx #31
-       lda f_state,x
        cmp #FS_DIVE
        bne +
        iny
+       dex
        bpl -
        cpy dive_max
        bcs .r
        ; a random docked slot (scan from a random start)
        jsr rand
        and #31
        tax
        ldy #32
-       lda f_state,x
        cmp #FS_HOME
        beq .found
        inx
        txa
        and #31
        tax
        dey
        bne -
.r      rts
.found  stx e_slot
        txa                     ; right half loops out to the right
        and #4
        beq +
        lda #$80
+       sta e_mir
        jsr launch_dive
        ; a warden takes up to two moths below it along
        lda e_slot
        cmp #8
        bcs .r
        lda #2
        sta e_esc
        lda e_slot
        clc
        adc #7
        jsr escort
        lda e_slot
        clc
        adc #9
        jsr escort
        lda e_slot
        clc
        adc #8
        ; fall through

; Slot A dives along if docked and escorts are left.
!zone escort
escort
        ldy e_esc
        beq .r
        tax
        lda f_state,x
        cmp #FS_HOME
        bne .r
        txa
        pha
        lda e_slot
        sta e_lead
        pla
        sta e_slot
        jsr launch_dive
        lda e_lead
        sta e_slot
        dec e_esc
.r      rts

; Slot e_slot leaves the formation on the dive path (mirrored: e_mir).
!zone launch_dive
launch_dive
        ldy #V_FLY
        lda #N_FLY
        jsr obj_alloc
        bcs .r
        stx e_obj
        ldy e_slot
        tya
        sta o_slot,x
        lda #FS_DIVE
        sta f_state,y
        lda slot_type,y
        ldx f_hits,y
        beq +
        lda #3
+       ldx e_obj
        sta o_anim,x
        ldx e_slot
        lda #0
        jsr draw_slot
        jsr slot_pos
        ldx e_obj
        jsr set_pos
        lda #PATH_DIVE
        jsr fly_launch
        jsr sfx_dive
.r      rts

; --------------------------------------------------------------- spawning
!zone spawn_update
spawn_update
        lda spawn_group
        cmp #5
        bcs .r
        dec spawn_timer
        bne .r
        lda #8
        sta spawn_timer
.entry  lda spawn_ptr
        sta ptr2
        lda spawn_ptr + 1
        sta ptr2 + 1
        ldy spawn_idx
        lda (ptr2),y
        cmp #$ff
        beq .group
        sta e_entry
        ldy #0
        lda (ptr2),y
        sta e_path
        ldy #V_FLY
        lda #N_FLY
        jsr obj_alloc
        bcs .wait
        inc spawn_idx
        jsr spawn_one
        lda e_entry
        bmi .entry              ; pair: the partner starts in the same frame
.r      rts
.wait   lda #1
        sta spawn_timer
        rts
.group  inc spawn_group
        lda #60
        ldy bonus
        beq +
        lda #36
+       sta spawn_timer
        ; fall through

; Pointer to group spawn_group of this wave's kind.
!zone spawn_set
spawn_set
        lda spawn_group
        ldy bonus
        beq +
        clc
        adc #5
+       tay
        lda group_lo,y
        sta spawn_ptr
        lda group_hi,y
        sta spawn_ptr + 1
        lda #1
        sta spawn_idx
        rts

; New flyer X for entry e_entry on path e_path.
!zone spawn_one
spawn_one
        lda e_entry
        and #$40
        beq +
        lda #$80
+       sta e_mir
        lda bonus
        bne .bonus
        lda e_entry
        and #$3f
        sta o_slot,x
        tay
        lda #FS_ENTER
        sta f_state,y
        lda slot_type,y
        sta o_anim,x
        jmp .go
.bonus  lda #$ff
        sta o_slot,x
        lda e_entry
        and #3
        sta o_anim,x
.go     lda e_path
        jmp path_start

; ------------------------------------------------------------- collisions
; Player shots against the formation and the flyers.
!zone pshot_hits
pshot_hits
        ldx #V_PSHOT
.loop   stx e_shot
        lda o_type,x
        beq .next
        lda c_y,x
        cmp #$ff
        beq .next
        sta pyl
        lda c_xl,x
        clc
        adc #11
        sta pxl
        lda c_xh,x
        adc #0
        sta pxh
        jsr hit_formation
        bcs .kill
        jsr hit_flyers
        bcc .next
.kill   ldx e_shot
        lda #T_FREE
        sta o_type,x
        lda #$ff
        sta v_y,x
        sta c_y,x
.next   ldx e_shot
        inx
        cpx #V_PSHOT + N_PSHOT
        bne .loop
        rts

; Point pxl/pxh, pyl inside a docked enemy? Carry set = hit (handled).
!zone hit_formation
hit_formation
        lda fx
        clc
        adc #SLOT_X0
        sta tmp3
        lda pxl
        sec
        sbc tmp3
        sta tmp3
        lda pxh
        sbc #0
        bne .miss
        lda tmp3
        cmp #184
        bcs .miss
        ldx #0
-       cmp #24
        bcc +
        sbc #24
        inx
        bne -
+       cmp #16
        bcs .miss
        stx tmp4
        lda pyl
        sec
        sbc #SLOT_Y0
        bcc .miss
        cmp #88
        bcs .miss
        ldx #0
-       cmp #24
        bcc +
        sbc #24
        inx
        bne -
+       cmp #16
        bcs .miss
        txa
        asl
        asl
        asl
        ora tmp4
        tax
        lda f_state,x
        cmp #FS_HOME
        bne .miss
        jsr hit_slot
        sec
        rts
.miss   clc
        rts

; Docked enemy in slot X is hit.
!zone hit_slot
hit_slot
        lda slot_type,x
        cmp #2
        bne .kill
        lda f_hits,x
        bne .kill
        inc f_hits,x
        ldy #3
        jsr slot_look
        lda #1
        jsr draw_slot
        jmp sfx_hit
.kill   stx e_slot
        lda #0
        jsr draw_slot
        lda #FS_NONE
        sta f_state,x
        jsr slot_pos
        jsr explode_at
        ldx e_slot
        lda slot_type,x
        cmp #2
        bne +
        jsr maybe_chip
+       ldx e_slot
        ldy slot_type,x
        lda score_home_lo,y
        ldx score_home_hi,y
        jsr add_score
        dec alive
        rts

; Point pxl/pxh, pyl inside a flyer? Carry set = hit (handled).
!zone hit_flyers
hit_flyers
        ldx #V_FLY
.loop   lda o_type,x
        cmp #T_FLY
        bne .next
        lda c_y,x
        cmp #$ff
        beq .next
        lda pxl
        sec
        sbc c_xl,x
        sta tmp3
        lda pxh
        sbc c_xh,x
        bne .next
        lda tmp3
        sec
        sbc #4
        cmp #16
        bcs .next
        lda pyl
        sec
        sbc c_y,x
        clc
        adc #4
        cmp #22
        bcs .next
        lda #0
        sta e_force
        jsr hit_flyer
        sec
        rts
.next   inx
        cpx #V_FLY + N_FLY
        bne .loop
        clc
        rts

; Flyer X is hit (e_force ≠ 0: destroyed whatever it is).
!zone hit_flyer
hit_flyer
        lda e_force
        bne .kill
        lda o_anim,x
        cmp #2
        bne .kill
        lda #3
        sta o_anim,x
        ldy o_slot,x
        bmi +
        lda #1
        sta f_hits,y
        stx e_fly
        tya
        tax
        ldy #3
        jsr slot_look
        ldx e_fly
+       jmp sfx_hit
.kill   stx e_obj
        jsr obj_pixel
        jsr explode_at
        ldx e_obj
        lda o_anim,x
        cmp #2
        bcc +
        jsr maybe_chip
+       ldx e_obj
        ldy o_slot,x
        bmi .bonus
        lda f_state,y
        cmp #FS_ENTER
        bne +
        dec incoming
+       lda #FS_NONE
        sta f_state,y
        lda #0
        sta f_hits,y
        jmp .score
.bonus  inc bonus_hits
.score  ldy o_anim,x
        lda score_dive_lo,y
        pha
        lda score_dive_hi,y
        tax
        pla
        jsr add_score
        ldx e_obj
        jmp fly_gone

; Ship against enemy shots, flyers and the power chip.
!zone ship_hits
ship_hits
        lda ship_dead
        beq +
        rts
+       ldx #V_ESHOT
.eshot  lda o_type,x
        beq .enext
        lda c_y,x
        cmp #$ff
        beq .enext
        sec
        sbc #SHIP_Y + 1
        cmp #14
        bcs .enext
        ; shot pixel x (c_x + 11) − (ship_x + 4) in 0..15
        lda c_xl,x
        clc
        adc #7
        sta tmp3
        lda c_xh,x
        adc #0
        sta tmp4
        lda tmp3
        sec
        sbc ship_x
        sta tmp3
        lda tmp4
        sbc ship_x + 1
        bne .enext
        lda tmp3
        cmp #16
        bcs .enext
        lda #T_FREE
        sta o_type,x
        lda #$ff
        sta v_y,x
        sta c_y,x
        jmp player_die
.enext  inx
        cpx #V_ESHOT + N_ESHOT
        bne .eshot
        ; flyers: boxes overlap
        ldx #V_FLY
.fly    lda o_type,x
        cmp #T_FLY
        bne .fnext
        jsr near_ship
        bcc .fnext
        lda #1
        sta e_force
        jsr hit_flyer
        jmp player_die
.fnext  inx
        cpx #V_FLY + N_FLY
        bne .fly
        ; power chip
        ldx #V_FX
.chip   lda o_type,x
        cmp #T_CHIP
        bne .cnext
        jsr near_ship
        bcc .cnext
        lda #T_FREE
        sta o_type,x
        lda #$ff
        sta v_y,x
        sta c_y,x
        lda #1
        sta dual
        lda #$00
        ldx #$10                ; 1000
        jsr add_score
        jmp sfx_chip
.cnext  inx
        cpx #V_FX + N_FX
        bne .chip
        rts

; Carry set when object X's sprite box (±13 px x, ±12 px y) meets the ship.
!zone near_ship
near_ship
        lda c_y,x
        cmp #$ff
        beq .no
        sec
        sbc #SHIP_Y - 13
        cmp #25
        bcs .no
        lda c_xl,x
        clc
        adc #13
        sta tmp3
        lda c_xh,x
        adc #0
        sta tmp4
        lda tmp3
        sec
        sbc ship_x
        sta tmp3
        lda tmp4
        sbc ship_x + 1
        bne .no
        lda tmp3
        cmp #27
        bcs .no
        sec
        rts
.no     clc
        rts

!zone player_die
player_die
        lda #1
        sta ship_dead
        lda #0
        sta dual
        sta gtimer
        lda #GS_DEAD
        sta gstate
        lda ship_x
        sta tmp0
        lda ship_x + 1
        sta tmp1
        lda #SHIP_Y
        sta tmp2
        ldy #V_FX
        lda #N_FX
        jsr obj_alloc
        bcs +
        jsr set_pos
        lda #T_PEXPL
        jsr fx_start
+       lda #24
        sta shake
        lda #8
        sta flash
        lda #30
        sta fx_glitch
        jmp sfx_die

; --------------------------------------------------------------- effects
; Explosion at sprite position tmp0-tmp2 (keeps tmp0-tmp2).
!zone explode_at
explode_at
        ldy #V_FX
        lda #N_FX
        jsr obj_alloc
        bcs .r
        jsr set_pos
        lda #T_EXPL
        jsr fx_start
        jmp sfx_boom
.r      rts

; FX object X of type A starts (still, timer 0).
!zone fx_start
fx_start
        sta o_type,x
        lda #0
        sta o_vx,x
        sta o_vy,x
        sta o_vxf,x
        sta o_vyf,x
        sta o_timer,x
        rts

; A falling power chip at tmp0-tmp2 (wardens, now and then).
!zone maybe_chip
maybe_chip
        lda dual
        bne .r
        ldx #V_FX
-       lda o_type,x
        cmp #T_CHIP
        beq .r
        inx
        cpx #V_FX + N_FX
        bne -
        jsr rand
        and #3
        bne .r
        ldy #V_FX
        lda #N_FX
        jsr obj_alloc
        bcs .r
        jsr set_pos
        lda #T_CHIP
        jsr fx_start
        lda #20                 ; 1.25 px per frame
        jsr set_vy16
.r      rts

!zone fx_update
fx_update
        ldx #V_FX
.loop   lda o_type,x
        bne +
        jmp .hide
+       inc o_timer,x
        cmp #T_CHIP
        beq .chip
        cmp #T_PEXPL
        beq .pexpl
        ; enemy explosion: 6 frames × 3
        lda o_timer,x
        ldy #0
-       cmp #3
        bcc +
        sbc #3
        iny
        bne -
+       cpy #6
        bcs .kill
        lda expl_col,y
        sta o_col,x
        tya
        clc
        adc #SPR0 + SPR_EXPL0
        sta o_ptr,x
        jsr obj_show
        jmp .next
.pexpl  lda o_timer,x
        lsr
        lsr
        lsr
        cmp #6
        bcs .kill
        tay
        lda pexpl_col,y
        sta o_col,x
        tya
        clc
        adc #SPR0 + SPR_PEXPL0
        sta o_ptr,x
        jsr obj_show
        jmp .next
.chip   jsr obj_move
        jsr off_screen
        bcs .kill
        lda tmp2
        cmp #212
        bcs .kill
        lda o_timer,x
        and #8
        beq +
        lda #1
+       clc
        adc #SPR0 + SPR_CHIP0
        sta o_ptr,x
        lda o_timer,x
        lsr
        lsr
        and #7
        tay
        lda chip_col,y
        sta o_col,x
        jsr obj_show
        jmp .next
.kill   lda #T_FREE
        sta o_type,x
.hide   lda #$ff
        sta v_y,x
        sta c_y,x
.next   inx
        cpx #V_FX + N_FX
        beq +
        jmp .loop
+       rts

; ------------------------------------------------------------ game states
!zone wave_start
wave_start
        jsr form_init
        lda #0
        sta spawn_group
        sta bonus_hits
        lda #1
        sta spawn_timer
        lda wave
        and #3
        cmp #2
        bne .normal
        lda #1
        sta bonus
        lda #40
        sta alive
        lda #0
        sta incoming
        jmp +
.normal lda #0
        sta bonus
        lda #28
        sta alive
        sta incoming
+       jsr spawn_set
        ; difficulty: more divers, sooner, more shots with every wave
        lda wave
        lsr
        clc
        adc #1
        cmp #4
        bcc +
        lda #4
+       sta dive_max
        lda wave
        cmp #8
        bcc +
        lda #8
+       asl
        asl
        asl
        eor #$ff
        sec
        adc #100                ; 100 − 8·wave
        sta dive_base
        lda #60
        sta dive_timer
        lda wave
        lsr
        clc
        adc #2
        cmp #N_ESHOT
        bcc +
        lda #N_ESHOT
+       sta eshot_max
        lda wave
        cmp #6
        bcc +
        lda #6
+       asl
        adc #40                 ; 2.5 px per frame + 1/8 px per wave
        sta eshot_speed
        lda #40
        sec
        sbc wave
        sbc wave
        cmp #12
        bcs +
        lda #12
+       sta fire_gap
        lda #GS_READY
        sta gstate
        lda #0
        sta gtimer
        ; banner
        lda bonus
        beq +
        ldx #txt_bonus - texts
        jmp banner_show
+       ldx #txt_wave - texts
        jsr banner_show
        lda wave_bcd
        ldx #BANNER_X + 5
        jmp banner_bcd

!zone state_update
state_update
        inc gtimer
        lda gstate
        cmp #GS_READY
        beq .ready
        cmp #GS_PLAY
        beq .play
        cmp #GS_DEAD
        beq .dead
        cmp #GS_CLEAR
        bne +
        jmp .clear
+       jmp .over

.ready  lda gtimer
        cmp #110
        bcc .r
        jsr banner_clear
        lda #GS_PLAY
        sta gstate
.r      rts

.play   jsr spawn_update
        jsr dive_update
        lda alive
        bne .r
        lda #GS_CLEAR
        sta gstate
        lda #0
        sta gtimer
        lda bonus
        beq .r
        ; bonus round result: 100 per hit, 10000 for all 40
        ldx #txt_hits - texts
        jsr banner_show
        lda bonus_hits
        jsr bin2bcd
        ldx #BANNER_X + 5
        jsr banner_bcd
        lda bonus_hits
        cmp #40
        bne +
        lda #$00
        ldx #$00
        ldy #$01
        jmp add_score_big
+       ldy bonus_hits
        beq .r
-       lda #$00
        ldx #$01
        tya
        pha
        lda #$00
        jsr add_score
        pla
        tay
        dey
        bne -
        rts

.dead   jsr spawn_update
        lda gtimer
        cmp #140
        bcc .r2
        ; wait until no diver is out
        ldx #31
-       lda f_state,x
        cmp #FS_DIVE
        beq .r2
        dex
        bpl -
        ; enemy shots gone too
        ldx #V_ESHOT
-       lda o_type,x
        bne .r2
        inx
        cpx #V_ESHOT + N_ESHOT
        bne -
        lda lives
        bne +
        lda #GS_OVER
        sta gstate
        lda #SONG_OVER
        jsr music_play
        lda #0
        sta gtimer
        ldx #txt_over - texts
        jmp banner_show
+       dec lives
        lda #1
        sta hud_dirty
        jsr player_init
        lda #90
        sta dive_timer
        lda alive
        beq +
        lda #GS_PLAY
        sta gstate
.r2     rts
+       lda #GS_CLEAR
        sta gstate
        lda #0
        sta gtimer
        rts

.clear  lda gtimer
        cmp #130
        bcc .r2
        jsr banner_clear
        inc wave
        sed
        lda wave_bcd
        clc
        adc #1
        sta wave_bcd
        cld
        lda #1
        sta hud_dirty
        jmp wave_start

.over   lda gtimer
        cmp #250
        bcc .r2
        jsr banner_clear
        jmp title_start

; A (0-99) → BCD in A.
!zone bin2bcd
bin2bcd
        tax
        lda #0
        sed
-       cpx #0
        beq +
        clc
        adc #1
        dex
        jmp -
+       cld
        rts

; Score += $YYXXAA (BCD, three bytes: Y high, X mid, A low).
!zone add_score_big
add_score_big
        sty tmp6
        jsr add_score
        sed
        lda score
        clc
        adc tmp6
        sta score
        cld
        lda #1
        sta hud_dirty
        rts

; ----------------------------------------------------------------- banner
BANNER_X = 15

; Text X (offset into texts, $ff-terminated) centred-ish in the banner row.
!zone banner_show
banner_show
        ldy #BANNER_X
-       lda texts,x
        cmp #$ff
        beq +
        sta SCREEN + BANNER_ROW * 40,y
        lda #WHITE
        sta COLRAM + BANNER_ROW * 40,y
        inx
        iny
        bne -
+       rts

; Two BCD digits of A at column X of the banner row.
!zone banner_bcd
banner_bcd
        pha
        lsr
        lsr
        lsr
        lsr
        ora #$30
        sta SCREEN + BANNER_ROW * 40,x
        pla
        and #15
        ora #$30
        sta SCREEN + BANNER_ROW * 40 + 1,x
        lda #WHITE
        sta COLRAM + BANNER_ROW * 40,x
        sta COLRAM + BANNER_ROW * 40 + 1,x
        rts

!zone banner_clear
banner_clear
        lda #BLANK
        ldx #39
-       sta SCREEN + BANNER_ROW * 40,x
        dex
        bpl -
        rts

texts
txt_wave  !scr "wave", $ff
txt_bonus !scr "bonus round", $ff
txt_hits  !scr "hits", $ff
txt_over  !scr "game over", $ff

; ----------------------------------------------------------------- tables
!zone slot_scr_lo
slot_scr_lo
!for s, 0, 31 { !byte <(SCREEN + (2 + 3 * (s >> 3)) * 40 + FX0 / 8 + 3 * (s & 7)) }
!zone slot_scr_hi
slot_scr_hi
!for s, 0, 31 { !byte >(SCREEN + (2 + 3 * (s >> 3)) * 40 + FX0 / 8 + 3 * (s & 7)) }
!zone slot_type
slot_type
        !byte 2,2,2,2,2,2,2,2
        !byte 1,1,1,1,1,1,1,1
        !byte 0,0,0,0,0,0,0,0
        !byte 0,0,0,0,0,0,0,0
!zone col3
col3
!for s, 0, 31 { !byte 3 * (s & 7) }
!zone col_x
col_x
!for c, 0, 7 { !byte SLOT_X0 - 4 + 24 * c }
!zone row_y
row_y
!for r, 0, 3 { !byte SLOT_Y0 - 2 + 24 * r }
!zone type_col
type_col !byte CYAN, PURPLE, RED, YELLOW     ; mite, moth, warden, hit warden
!zone score_home_lo
; scores (BCD): docked 50 / 80 / 150, diving 100 / 160 / 400
score_home_lo !byte $50, $80, $50, $50
score_home_hi !byte $00, $00, $01, $01
score_dive_lo !byte $00, $60, $00, $00
score_dive_hi !byte $01, $01, $04, $04
!zone expl_col
expl_col  !byte WHITE, YELLOW, YELLOW, ORANGE, RED, BROWN
pexpl_col !byte WHITE, WHITE, LBLUE, CYAN, BLUE, BLUE
chip_col  !byte GREEN, LGREEN, WHITE, LGREEN, GREEN, CYAN, WHITE, CYAN

; Entry groups: path, then entries (slot | $40 mirrored | $80 partner follows
; in the same frame), $ff. Bonus groups use the type (0-2) instead of a slot.
!zone group_lo
group_lo !byte <grp0, <grp1, <grp2, <grp3, <grp4
         !byte <bgrp0, <bgrp1, <bgrp2, <bgrp3, <bgrp4
group_hi !byte >grp0, >grp1, >grp2, >grp3, >grp4
         !byte >bgrp0, >bgrp1, >bgrp2, >bgrp3, >bgrp4
grp0  !byte PATH_SWOOP, 11+$80, 12+$40, 19+$80, 20+$40, 10+$80, 13+$40, 18+$80, 21+$40, $ff
grp1  !byte PATH_SIDE, 2, 9, 3, 8, $ff
grp2  !byte PATH_SIDE, 5+$40, 14+$40, 4+$40, 15+$40, $ff
grp3  !byte PATH_CORNER, 16+$80, 23+$40, 17+$80, 22+$40, 24+$80, 31+$40, 25+$80, 30+$40, $ff
grp4  !byte PATH_SWOOP, 26+$80, 29+$40, 27+$80, 28+$40, $ff
bgrp0 !byte PATH_BONUS1, 0+$80, 0+$40, 0+$80, 0+$40, 0+$80, 0+$40, 0+$80, 0+$40, $ff
bgrp1 !byte PATH_BONUS2, 1+$80, 1+$40, 1+$80, 1+$40, 1+$80, 1+$40, 1+$80, 1+$40, $ff
bgrp2 !byte PATH_BONUS1, 2, 2, 2, 2, 2, 2, 2, 2, $ff
bgrp3 !byte PATH_BONUS1, 1+$40, 1+$40, 1+$40, 1+$40, 1+$40, 1+$40, 1+$40, 1+$40, $ff
bgrp4 !byte PATH_BONUS2, 0+$80, 2+$40, 0+$80, 2+$40, 0+$80, 2+$40, 0+$80, 2+$40, $ff
