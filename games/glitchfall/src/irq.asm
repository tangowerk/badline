; GLITCHFALL – game IRQ chain and sprite multiplexer (display side)
;
; Per frame: top (upper border: playfield registers, first 8 sprites) →
; multiplexer IRQs (reuse a hardware sprite once its previous user has ended) →
; HUD (copper bar line by line, HUD registers) → bottom (frame work: music,
; list swap, frame counter) → top …
;
; Display lists are double-buffered: entries [mshow, mend) are shown, the main
; loop builds the other half (base mbuild) and sets mbuilt; the bottom IRQ swaps.

!macro irq_enter {
        sta zp_a
        stx zp_x
        sty zp_y
        !if PROFILE {
        lda $d012
        sta prof_irq_in
        }
}
!macro irq_leave {
        !if PROFILE {
        lda $d012
        sec
        sbc prof_irq_in
        cmp prof_irq_max
        bcc +
        sta prof_irq_max
        lda $fffe               ; handler that comes next = who it was (approx.)
        sta prof_irq_who
        lda $d012
        sta prof_irq_line
+
        }
        lda #$ff
        sta $d019
        ldy zp_y
        ldx zp_x
        lda zp_a
        rti
}
!macro next_irq .line, .handler {
        lda #<.handler
        sta $fffe
        lda #>.handler
        sta $ffff
        lda #.line
        sta $d012
}

!zone nmi
nmi     rti

; ------------------------------------------------------------------ top
!zone irq_top
irq_top
        +irq_enter
        lda d011_pf
        sta $d011
        lda d016_pf
        sta $d016
        lda fx_d018             ; D018_GAME, or the logo charset while glitching
        sta $d018
        lda fx_bg               ; black, or a flash
        sta $d021
        lda border
        sta $d020
        ; sprites: enable as many as the list holds (up to 8)
        lda mend
        sec
        sbc mshow
        cmp #8
        bcc +
        lda #8
+       tax
        lda en_mask,x
        sta $d015
        ; program the first (up to) 8 entries
        ldy mshow
        sty mnext
-       cpy mend
        beq .top_done
        tya
        sec
        sbc mshow
        cmp #8
        bcs .top_done
        jsr mplex_set
        iny
        bne -
.top_done
        sty mnext
        jmp mplex_schedule

; ---------------------------------------------------------- multiplexer
!zone irq_mplex
irq_mplex
        +irq_enter
        ldy mnext
!zone mplex_loop
mplex_loop
        cpy mend
        beq mplex_finish
        ; free once the entry 8 before has ended: line >= its Y + 22
        lda d_y-8,y
        clc
        adc #22
        cmp $d012
        beq +
        bcs .later
+       jsr mplex_set
        iny
        bne mplex_loop
.later  sty mnext
        tax
        lda #<irq_mplex
        sta $fffe
        lda #>irq_mplex
        sta $ffff
        stx $d012
        ; reached meanwhile? then go on now (the IRQ would be missed)
        cpx $d012
        beq +
        bcs ++
+       ldy mnext
        jmp mplex_loop
++      +irq_leave

!zone mplex_schedule
mplex_schedule
        ldy mnext
        jmp mplex_loop

!zone mplex_finish
mplex_finish
        sty mnext
        +next_irq LINE_HUD, irq_hud
        +irq_leave

; Program display entry Y into hardware sprite (Y - mshow) & 7.
!zone mplex_set
mplex_set
        tya
        sec
        sbc mshow
        and #7
        tax
        lda d_col,y
        sta $d027,x
        lda d_ptr,y
        sta SPRPTR,x
        lda d_d010,y
        sta $d010
        txa
        asl
        tax
        lda d_xl,y
        sta $d000,x
        lda d_y,y
        sta $d001,x
        rts

!zone en_mask
en_mask !byte $00,$01,$03,$07,$0f,$1f,$3f,$7f,$ff

; ------------------------------------------------------------------ HUD
; Copper bar on row 22 (8 lines), then the HUD rows with XSCROLL 0.
!zone irq_hud
irq_hud
        +irq_enter
        !if PROFILE {
        lda $d012
        cmp prof_hud
        bcc +
        sta prof_hud
+
        }
        lda bar_phase
        and #31
        tax
        ldy #LINE_BAR
        ; Each colour is written right after the line starts (cycle < 16, left
        ; of the 38-column window); the poll absorbs the bad-line stalls.
.bar    lda bar_cols,x
-       cpy $d012             ; until the line is reached (or passed: never a whole frame)
        beq +
        bcs -
+
        sta $d021
        inx
        iny
        cpy #LINE_BAR + 7
        bne .bar
        ; last bar line (234, empty row): also the HUD's XSCROLL
        lda bar_cols,x
-       cpy $d012             ; until the line is reached (or passed: never a whole frame)
        beq +
        bcs -
+
        sta $d021
        lda #$00                ; HUD: hires, XSCROLL 0, 38 columns
        sta $d016
        lda #D018_GAME          ; the HUD never glitches
        sta $d018
        iny
        ldx #BLACK
-       cpy $d012             ; until the line is reached (or passed: never a whole frame)
        beq +
        bcs -
+
        stx $d021
        +next_irq LINE_BOTTOM, irq_bottom
        +irq_leave

!zone delay40
delay40 ; jsr + rts + 14 nops = 40 cycles, no registers touched
        !fill 14, $ea
        rts

; Bar colours (wrap by AND 31 plus 8 lines of read-ahead).
!zone bar_cols
; 32 phases + 8 read-ahead: blue, fire and violet glows drifting through.
bar_cols
        !byte 6,14,3,1,3,14,6,11, 9,2,8,10,7,1,7,10, 8,2,9,11,4,10,15,1
        !byte 15,10,4,11,6,14,3,1
        !byte 3,14,6,11,9,2,8,10

; --------------------------------------------------------------- bottom
!zone irq_bottom
irq_bottom
        +irq_enter
        lda #0
        sta $d015
        ; swap display lists when a new one is ready
        lda mbuilt
        bne .new
        inc stale               ; no new list: the picture repeats
        jmp +
.new    lda #0
        sta mbuilt
        lda mbuild
        ldx mshow
        sta mshow
        stx mbuild
        clc
        adc mcount
        sta mend
+       inc frame
        bne +
        inc frame_hi
+       inc bar_phase
        jsr sound_frame
        +next_irq LINE_TOP, irq_top
        +irq_leave
