; GLITCHFALL – sprite multiplexer, main-loop side
;
; Objects write their virtual sprite (fixed slot = object index): v_y ($ff =
; hidden), v_xl/v_xh, v_col, v_ptr. mplex_build sorts the slots by Y (insertion
; sort on the order kept from the last frame: nearly sorted, so cheap), drops
; entries that would need a hardware sprite still in use (Y closer than 23
; lines to the entry 8 before) and writes the display list the IRQs show.

!zone mplex_init
mplex_init
        ldx #NV - 1
-       txa
        sta sorder,x
        lda #$ff
        sta v_y,x
        dex
        bpl -
        lda #0
        sta mshow
        sta mend
        sta mbuilt
        lda #NV
        sta mbuild
        rts

; Hide every virtual sprite (start of a frame's object pass).
!zone mplex_clear
mplex_clear
        lda #$ff
        ldx #NV - 1
-       sta v_y,x
        dex
        bpl -
        rts

!zone mplex_build
mplex_build
        ; wait while the last list has not been taken yet (one per frame)
        lda mbuilt
        beq +
        rts
+       ; ---- insertion sort of sorder by v_y
        ldx #1
.outer  ldy sorder,x
        lda v_y,y
        cmp #$ff                ; hidden: the largest key never moves
        beq .skip_h
        stx sort_i
        sty sort_idx
        sta sort_key
        txa
        tay                     ; Y = j
.inner  ldx sorder-1,y
        lda v_y,x
        cmp sort_key
        bcc .place              ; v_y[j-1] < key: insert at j
        beq .place              ; equal: keep the order (stable)
        txa
        sta sorder,y
        dey
        bne .inner
.place  lda sort_idx
        sta sorder,y
        ldx sort_i
.skip_h inx
        cpx #NV
        bne .outer

        ; ---- display list into [mbuild, mbuild + n)
        lda #0
        sta tmp1                ; $D010 so far
        ldx mbuild
        stx tmp2                ; out index
        ldy #0
.build  sty tmp3
        lda sorder,y
        tay                     ; Y = slot
        lda v_y,y
        cmp #$ff
        beq .done               ; hidden ones sort last
        ; out position relative to the base
        sta tmp0
        lda tmp2
        sec
        sbc mbuild
        cmp #8
        bcc .take
        ; needs the hardware sprite of entry out-8: drop if too close
        ldx tmp2
        lda d_y-8,x
        clc
        adc #23
        cmp tmp0
        beq .take
        bcs .skip
.take   ldx tmp2
        lda tmp0
        sta d_y,x
        lda v_xl,y
        sta d_xl,x
        lda v_col,y
        sta d_col,x
        lda v_ptr,y
        sta d_ptr,x
        ; $D010 after this entry: bit (out - base) & 7
        txa
        sec
        sbc mbuild
        and #7
        tax
        lda bitmask,x
        eor #$ff
        and tmp1
        sta tmp1
        lda v_xh,y
        beq +
        lda bitmask,x
        ora tmp1
        sta tmp1
+       ldx tmp2
        lda tmp1
        sta d_d010,x
        inc tmp2
.skip   ldy tmp3
        iny
        cpy #NV
        bne .build
.done   lda tmp2
        sec
        sbc mbuild
        sta mcount
        lda #1
        sta mbuilt
        rts

!zone bitmask
bitmask !byte $01,$02,$04,$08,$10,$20,$40,$80
