; BAD-COPY user interface: pointer (1351 mouse in port 1, joystick in port
; 2), keys, buttons, value fields, track grids, status line, clock, sounds.
; Screen positions follow gfx.py (keep both in step).
;
; Input ports: CIA1 port A stays at $7F between frames - PA6 high/PA7 low
; selects control port 1 for the SID's POT inputs (the 1351 needs a stable
; selection for its 512-cycle measuring period), PA0-PA4 high so joystick 2
; can be read from $DC00. The keyboard scan changes port A only briefly.

sptr    = $f7           ; sound step pointer
cptr    = $f5           ; screen / colour pointer
mptr    = $f3           ; message pointer

ROW_VALUES = SCREEN + 10 * 40
ROW_TITLES = SCREEN + 13 * 40
ROW_TIME   = SCREEN + 21 * 40
ROW_STATUS = SCREEN + 23 * 40 + 2
MSG_LEN    = 36

MODES   = 6
TRACKS  = 40

; actions (index into act_tab)
A_GO = 0
A_STOP = 1
A_MODE = 2
A_VFY = 3
A_SRC = 4
A_DST = 5
A_S10U = 6
A_S1U = 7
A_S10D = 8
A_S1D = 9
A_E10U = 10
A_E1U = 11
A_E10D = 12
A_E1D = 13
A_SRC8 = 14
A_SRC9 = 15
A_DST8 = 16
A_DST9 = 17

; cell keys (order of cell_code/cell_color from gfx.py: " ORWVFE-123456789")
K_OPEN = 0
K_OK = 1
K_READ = 2
K_WRITE = 3
K_SKIP = 7
K_ERR1 = 8

ui_init
        lda #0
        sta mode
        sta vfy
        sta run
        lda #8
        sta srcdrv
        lda #9
        sta dstdrv
        lda #1
        sta tstart
        lda #35
        sta tend
        lda #<160
        sta px
        lda #>160
        sta px+1
        lda #100
        sta py
        lda $d419
        sta oldpot
        lda $d41a
        sta oldpot+1
        lda #$7f
        sta $dc00
        jsr sid_init
        jsr draw_values
        jsr draw_grids
        jsr clock_reset
        lda #0          ; "Ready"
        jmp show_msg

ui_frame
        jsr read_input
        jsr move_pointer
        jsr events
        jsr demo_tick
        jsr clock_tick
        jmp sound_tick

; ---------------------------------------------------------------- input ---
read_input
        ; 1351 mouse: proportional mode, POTX/POTY bits 1-6 = position
        lda $d419
        ldy #0
        jsr mouse_delta
        sta dx
        lda $d41a
        ldy #1
        jsr mouse_delta
        sta dy
        ; joystick 2 (active low)
        lda $dc00
        eor #$ff
        and #$1f
        sta joy2
        ; joystick 1 / mouse buttons, with no keyboard column selected
        lda #$ff
        sta $dc00
        lda $dc01
        sta joy1raw
        ; keyboard: rows held low by joystick 1 are ignored
        eor #$ff
        sta tmp         ; tmp = rows pulled by port 1
        ldx #7
-       lda colsel,x
        sta $dc00
        lda $dc01
        ora tmp
        eor #$ff
        sta keys,x
        dex
        bpl -
        lda #$7f        ; back to: POT port 1, joystick 2 readable
        sta $dc00
        ; fire: mouse left / joystick 1 fire / joystick 2 fire
        lda joy1raw
        eor #$ff
        ora joy2
        and #$10
        sta fire
        rts

colsel  !byte $fe, $fd, $fb, $f7, $ef, $df, $bf, $7f

; A = new POT value, Y = axis. Returns the signed movement (bit 0 of the
; POT value is noise); the old value only moves on when there was a step.
mouse_delta
        sta tmp
        sec
        sbc oldpot,y
        and #$7f
        cmp #$40
        bcs .neg
        lsr
        beq .none
        pha
        lda tmp
        sta oldpot,y
        pla
        rts
.neg    ora #$c0
        cmp #$ff
        beq .none
        sec
        ror
        pha
        lda tmp
        sta oldpot,y
        pla
        rts
.none   lda #0
        rts

; Pointer: mouse movement plus joystick 2 (2 pixels per frame, 4 after a
; quarter of a second held).
move_pointer
        lda joy2
        and #$0f
        bne +
        sta jhold
        beq .mouse
+       inc jhold
        bne +
        dec jhold
+       ldx #2
        lda jhold
        cmp #13
        bcc +
        ldx #4
+       stx jspeed
        lda joy2
        lsr             ; up
        bcc +
        pha
        lda dy
        clc
        adc jspeed
        sta dy
        pla
+       lsr             ; down
        bcc +
        pha
        lda dy
        sec
        sbc jspeed
        sta dy
        pla
+       lsr             ; left
        bcc +
        pha
        lda dx
        sec
        sbc jspeed
        sta dx
        pla
+       lsr             ; right
        bcc .mouse
        lda dx
        clc
        adc jspeed
        sta dx
.mouse  ; x += dx (signed), clamp 0..319
        lda dx
        ldx #0
        cmp #$80
        bcc +
        dex
+       clc
        adc px
        sta px
        txa
        adc px+1
        sta px+1
        bpl +
        lda #0
        sta px
        sta px+1
        beq .y
+       cmp #>320
        bcc .y
        lda px
        cmp #<320
        bcc .y
        lda #<319
        sta px
        lda #>319
        sta px+1
.y      ; y -= dy (the 1351 counts up when moved away), clamp 0..199
        lda py
        sec
        sbc dy
        ldx dy
        bmi .down
        bcs .clampy     ; moved up, no underflow
        lda #0
        beq .clampy
.down   bcc .clampy     ; moved down: carry clear = no wrap
        lda #199
.clampy cmp #200
        bcc +
        lda #199
+       sta py
        ; sprites 0/1, hot spot at sprite pixel (1,1)
        lda px
        clc
        adc #23
        sta $d000
        sta $d002
        lda px+1
        adc #0
        beq +
        lda #$03
+       sta tmp
        lda #SPRITE_MSB & $fc
        ora tmp
        sta $d010
        lda py
        clc
        adc #49
        sta $d001
        sta $d003
        rts

; --------------------------------------------------------------- events ---
events
        ; click: fire pressed this frame
        lda fire
        beq .nofire
        cmp fireprev
        beq .nofire
        jsr hit_test
.nofire lda fire
        sta fireprev
        ; keys pressed this frame
        ldx #0
.key    lda keytab,x
        bmi .keysdone
        tay             ; column
        lda keys,y
        and keytab+1,x
        beq .next
        lda keysprev,y
        and keytab+1,x
        bne .next
        txa
        pha
        lda keytab+2,x
        jsr action
        pla
        tax
.next   inx
        inx
        inx
        bne .key
.keysdone
        ldx #7
-       lda keys,x
        sta keysprev,x
        dex
        bpl -
        rts

; column / row of the pointer's hot spot -> region table -> action
hit_test
        lda px+1
        lsr
        lda px
        ror
        lsr
        lsr
        sta col
        lda py
        lsr
        lsr
        lsr
        sta row
        ldx #0
-       lda regions,x
        bmi .miss
        cmp row
        bne +
        lda col
        cmp regions+1,x
        bcc +
        lda regions+2,x
        cmp col
        bcc +
        lda regions+3,x
        jmp action
+       inx
        inx
        inx
        inx
        bne -
.miss   rts

; A = action. While a copy runs only STOP is taken.
action  ldx run
        beq +
        cmp #A_STOP
        beq +
        rts
+       asl
        tax
        lda act_tab+1,x
        pha
        lda act_tab,x
        pha
        rts

act_tab !word act_go-1, act_stop-1, act_mode-1, act_vfy-1, act_src-1
        !word act_dst-1, act_s10u-1, act_s1u-1, act_s10d-1, act_s1d-1
        !word act_e10u-1, act_e1u-1, act_e10d-1, act_e1d-1
        !word act_src8-1, act_src9-1, act_dst8-1, act_dst9-1

; settings changed: redraw, click
changed jsr draw_values
        lda #SFX_CLICK
        jmp sound

act_mode
        inc mode
        lda mode
        cmp #MODES
        bcc changed
        lda #0
        sta mode
        beq changed
act_vfy lda vfy
        eor #1
        sta vfy
        bpl changed
act_src lda srcdrv
        eor #1          ; 8 <-> 9
        sta srcdrv
        bne changed
act_dst lda dstdrv
        eor #1
        sta dstdrv
        bne changed
act_src8
        lda #8
        sta srcdrv
        bne changed
act_src9
        lda #9
        sta srcdrv
        bne changed
act_dst8
        lda #8
        sta dstdrv
        bne changed
act_dst9
        lda #9
        sta dstdrv
        bne changed
act_s10u
        lda #10
        bne start_by
act_s1u lda #1
        bne start_by
act_s10d
        lda #256 - 10
        bne start_by
act_s1d lda #255
start_by
        clc
        adc tstart
        jsr clamp_track
        sta tstart
        cmp tend
        bcc +
        sta tend
+       jsr draw_grids
        jmp changed
act_e10u
        lda #10
        bne end_by
act_e1u lda #1
        bne end_by
act_e10d
        lda #256 - 10
        bne end_by
act_e1d lda #255
end_by  clc
        adc tend
        jsr clamp_track
        sta tend
        cmp tstart
        bcs +
        sta tstart
+       jsr draw_grids
        jmp changed

; A = track number after +/-: 1..TRACKS
clamp_track
        cmp #TRACKS + 1
        bcc +
        cmp #$c0        ; went below 1 (wrapped negative)
        bcs .low
        lda #TRACKS
        rts
+       cmp #0
        bne +
.low    lda #1
+       rts

act_go  jsr clock_reset
        jsr draw_grids
        lda tstart
        sta step
        lda #1
        sta wait
        sta run
        lda #SFX_CLICK
        jmp sound

act_stop
        lda run
        beq +
        lda #0
        sta run
        lda #3          ; "stopped"
        jsr show_msg
        lda #SFX_STOP
        jmp sound
+       rts

; ------------------------------------------------------------ demo copy ---
; Animates the grids like an 8->9 copy that reads one track ahead of the
; write; track 7 reports two bad sectors. Replaced by the real copy in S2.
DEMO_FRAMES = 9

demo_tick
        lda run
        bne +
        rts
+       dec wait
        beq +
        rts
+       lda #DEMO_FRAMES
        sta wait
        ; a = step-2: target done
        lda step
        sec
        sbc #2
        jsr in_range
        bcc +
        tax
        lda #K_OK
        ldy #GRID_DST
        jsr set_cell
+       ; b = step-1: source done (or error), target writing
        lda step
        sec
        sbc #1
        jsr in_range
        bcc .c
        tax
        lda #K_OK
        cpx #7
        bne +
        lda #K_ERR1 + 1 ; "2": two bad sectors
+       ldy #GRID_SRC
        jsr set_cell
        lda #K_WRITE
        ldy #GRID_DST
        jsr set_cell
        cpx #7
        bne .c
        lda #SFX_ERROR
        jsr sound
.c      ; c = step: source reading
        lda step
        cmp tend
        beq +
        bcs .adv
+       tax
        lda #K_READ
        ldy #GRID_SRC
        jsr set_cell
        lda #1          ; "Copying track nn"
        jsr show_msg
        lda step
        ldx #14
        jsr msg_number
.adv    inc step
        lda tend
        clc
        adc #2
        cmp step
        bcs +
        lda #0
        sta run
        lda #2          ; "done"
        jsr show_msg
        lda #SFX_DONE
        jmp sound
+       rts

; C set when tstart <= A <= tend (A = track, may be 0 or "negative")
in_range
        cmp tstart
        bcc .no
        cmp tend
        beq .yes
        bcs .no
.yes    sec
        rts
.no     clc
        rts

; ---------------------------------------------------------------- grids ---
; Both grids: tracks in tstart..tend open, the others skipped.
draw_grids
        ldx #1
-       txa
        jsr in_range
        lda #K_OPEN
        bcs +
        lda #K_SKIP
+       pha
        ldy #GRID_SRC
        jsr set_cell
        pla
        ldy #GRID_DST
        jsr set_cell
        inx
        cpx #TRACKS + 1
        bne -
        rts

; X = track (1-40), A = cell key, Y = grid column. Keeps X.
set_cell
        sta tmp
        sty tmp2
        stx tmp3
        txa
        ldy #0
-       cmp #10
        bcc +
        sbc #10
        iny
        bne -
+       ; y = tens (grid row), a = units
        sec             ; + 1: cells start one column right of the grid
        adc tmp2
        clc
        adc grid_lo,y
        sta cptr
        lda grid_hi,y
        adc #0
        sta cptr+1
        ldx tmp
        ldy #0
        lda cell_code,x
        sta (cptr),y
        lda cptr+1
        clc
        adc #>($d800 - SCREEN)
        sta cptr+1
        lda cell_color,x
        sta (cptr),y
        ldx tmp3
        ldy tmp2
        rts

grid_lo !for r, 0, 4 { !byte <(SCREEN + (15 + r) * 40) }
grid_hi !for r, 0, 4 { !byte >(SCREEN + (15 + r) * 40) }

; --------------------------------------------------------------- values ---
draw_values
        ; mode name, 8 characters at row 10 column 4
        lda mode
        asl
        asl
        asl
        tax
        ldy #0
-       lda mode_names,x
        sta ROW_VALUES + 4,y
        inx
        iny
        cpy #8
        bne -
        lda tstart
        ldx #14
        jsr put_number
        lda tend
        ldx #20
        jsr put_number
        ; verify ON / OFF
        lda vfy
        asl
        adc vfy         ; * 3
        tax
        ldy #0
-       lda vfy_names,x
        sta ROW_VALUES + 24,y
        inx
        iny
        cpy #3
        bne -
        ; drives, also in the grid titles
        lda srcdrv
        ora #$30
        sta ROW_VALUES + 30
        sta ROW_TITLES + 25
        lda dstdrv
        ora #$30
        sta ROW_VALUES + 35
        sta ROW_TITLES + 37
        ; bulbs: sprite 2/3 above 8/9 (source), 4/5 below (target)
        ldx #LIT
        ldy #DARK
        lda srcdrv
        cmp #8
        beq +
        ldx #DARK
        ldy #LIT
+       stx $d029
        sty $d02a
        ldx #LIT
        ldy #DARK
        lda dstdrv
        cmp #8
        beq +
        ldx #DARK
        ldy #LIT
+       stx $d02b
        sty $d02c
        rts

LIT = $08               ; orange
DARK = $0f              ; light grey

; A = 0..99 -> two digits at row 10, column X
put_number
        jsr digits
        sta ROW_VALUES,x
        tya
        sta ROW_VALUES + 1,x
        rts

; A = 0..99 -> A = tens, Y = units (screen codes)
digits  ldy #$2f
        sec
-       iny
        sbc #10
        bcs -
        adc #$3a
        pha
        tya
        tay
        pla
        ; swap: A = tens, Y = units
        sta tmp
        tya
        ldy tmp
        rts

mode_names
        !scr "FULLCOPY", "BAM COPY", "VERIFY  ", "FORMAT  ", "CHECK   ", "ERASE   "
vfy_names
        !scr "OFFON "

; ---------------------------------------------------------------- clock ---
clock_reset
        lda #0
        sta ticks
        sta secs
        sta mins
        jmp draw_clock

clock_tick
        lda run
        beq +
        inc ticks
        lda ticks
        ldx $02a6       ; KERNAL: 1 = PAL
        cmp fps,x
        bcc +
        lda #0
        sta ticks
        inc secs
        lda secs
        cmp #60
        bcc draw_clock
        lda #0
        sta secs
        inc mins
        jmp draw_clock
+       rts
fps     !byte 60, 50

draw_clock
        lda mins
        jsr digits
        sta ROW_TIME + 34
        sty ROW_TIME + 35
        lda secs
        jsr digits
        sta ROW_TIME + 37
        sty ROW_TIME + 38
        rts

; --------------------------------------------------------------- status ---
; A = message number
show_msg
        tax
        lda msg_lo,x
        sta mptr
        lda msg_hi,x
        sta mptr+1
        ldy #MSG_LEN - 1
-       lda (mptr),y
        sta ROW_STATUS,y
        lda msg_col,x
        sta ROW_STATUS + $d800 - SCREEN,y
        dey
        bpl -
        rts

; A = number -> two digits in the status line at offset X
msg_number
        jsr digits
        sta ROW_STATUS,x
        tya
        sta ROW_STATUS + 1,x
        rts

!macro msg .text {
.m      !scr .text
        !fill .m + MSG_LEN - *, $20
}
msg0    +msg "Ready. Insert disks and press GO."
msg1    +msg "Copying track    (demo, no disk I/O)"
msg2    +msg "Operation done."
msg3    +msg "Operation stopped."
msg_lo  !byte <msg0, <msg1, <msg2, <msg3
msg_hi  !byte >msg0, >msg1, >msg2, >msg3
msg_col !byte $05, $07, $05, $02          ; green, yellow, green, red

; ---------------------------------------------------------------- sound ---
; Voice 1 plays short effects: steps of (control, frequency lo/hi, frames),
; ending with $ff. Each step gates the voice on and off again.
SFX_CLICK = 0
SFX_DONE = 1
SFX_ERROR = 2
SFX_STOP = 3
SFX_SWAP = 4

sid_init
        ldx #$18
        lda #0
-       sta $d400,x
        dex
        bpl -
        lda #$09        ; attack 2 ms, decay 750 ms
        sta $d405
        lda #$00
        sta $d406
        lda #$0f
        sta $d418
        rts

; A = effect
sound   tax
        lda sfx_lo,x
        sta sptr
        lda sfx_hi,x
        sta sptr+1
        lda #0
        sta sleft
        sta $d404       ; gate off: the next step retriggers
        lda #1
        sta splay
        rts

sound_tick
        lda splay
        beq .idle
        lda sleft
        beq .load
        dec sleft
        bne .idle
        lda sctrl       ; step over: gate off, on to the next one
        and #$fe
        sta $d404
        lda sptr
        clc
        adc #4
        sta sptr
        bcc .idle
        inc sptr+1
.idle   rts
.load   ldy #0
        lda (sptr),y
        cmp #$ff
        bne +
        lda #0
        sta splay
        rts
+       sta sctrl
        iny
        lda (sptr),y
        sta $d400
        iny
        lda (sptr),y
        sta $d401
        iny
        lda (sptr),y
        sta sleft
        lda sctrl
        sta $d404
        rts

; frequencies for the PAL clock (f * 17.03)
sfx_click !byte $81, $00, $40, 1, $ff
sfx_done  !byte $11, $9c, $45, 5, $11, $4c, $68, 5, $11, $38, $8b, 14, $ff
sfx_error !byte $21, $51, $07, 7, $00, $00, $00, 3, $21, $51, $07, 7, $ff
sfx_stop  !byte $11, $38, $8b, 4, $11, $9c, $45, 8, $ff
sfx_swap  !byte $11, $ac, $39, 4, $00, 0, 0, 2, $11, $01, $4d, 4, $00, 0, 0, 2, $11, $4c, $68, 8, $ff
sfx_lo  !byte <sfx_click, <sfx_done, <sfx_error, <sfx_stop, <sfx_swap
sfx_hi  !byte >sfx_click, >sfx_done, >sfx_error, >sfx_stop, >sfx_swap

; ---------------------------------------------------------------- tables ---
; clickable regions: row, first column, last column, action
regions
        !byte 8, 1, 2, A_GO
        !byte 10, 1, 2, A_STOP
        !byte 11, 1, 2, A_STOP
        !byte 8, 4, 8, A_MODE
        !byte 10, 4, 11, A_MODE
        !byte 9, 14, 14, A_S10U
        !byte 9, 15, 15, A_S1U
        !byte 11, 14, 14, A_S10D
        !byte 11, 15, 15, A_S1D
        !byte 9, 20, 20, A_E10U
        !byte 9, 21, 21, A_E1U
        !byte 11, 20, 20, A_E10D
        !byte 11, 21, 21, A_E1D
        !byte 8, 23, 26, A_VFY
        !byte 10, 24, 26, A_VFY
        !byte 8, 28, 31, A_SRC
        !byte 9, 30, 30, A_SRC
        !byte 10, 30, 30, A_SRC
        !byte 11, 30, 30, A_SRC
        !byte 8, 33, 36, A_DST
        !byte 9, 35, 35, A_DST
        !byte 10, 35, 35, A_DST
        !byte 11, 35, 35, A_DST
        !byte 14, 2, 5, A_SRC8
        !byte 15, 2, 5, A_SRC8
        !byte 14, 9, 12, A_SRC9
        !byte 15, 9, 12, A_SRC9
        !byte 19, 2, 5, A_DST8
        !byte 20, 2, 5, A_DST8
        !byte 19, 9, 12, A_DST9
        !byte 20, 9, 12, A_DST9
        !byte $ff

; keys: matrix column, row bit, action
keytab
        !byte 0, $10, A_GO      ; F1
        !byte 0, $02, A_GO      ; RETURN
        !byte 0, $20, A_STOP    ; F3
        !byte 7, $80, A_STOP    ; RUN/STOP
        !byte 0, $40, A_MODE    ; F5
        !byte 4, $10, A_MODE    ; M
        !byte 0, $08, A_VFY     ; F7
        !byte 3, $80, A_VFY     ; V
        !byte 1, $20, A_SRC     ; S
        !byte 2, $40, A_DST     ; T
        !byte 5, $80, A_S1D     ; ,
        !byte 5, $10, A_S1U     ; .
        !byte 5, $08, A_E1D     ; -
        !byte 5, $01, A_E1U     ; +
        !byte $ff

; ------------------------------------------------------------- variables ---
mode    !byte 0
vfy     !byte 0
srcdrv  !byte 8
dstdrv  !byte 9
tstart  !byte 1
tend    !byte 35
run     !byte 0
step    !byte 0
wait    !byte 0
px      !word 160
py      !byte 100
dx      !byte 0
dy      !byte 0
oldpot  !byte 0, 0
joy1raw !byte $ff
joy2    !byte 0
jhold   !byte 0
jspeed  !byte 2
fire    !byte 0
fireprev !byte 0
keys    !fill 8, 0
keysprev !fill 8, 0
col     !byte 0
row     !byte 0
tmp     !byte 0
tmp2    !byte 0
tmp3    !byte 0
ticks   !byte 0
secs    !byte 0
mins    !byte 0
sctrl   !byte 0
sleft   !byte 0
splay   !byte 0
