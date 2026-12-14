; BAD-COPY copy engine on the C64: drive detection, drive code upload, the
; clocked bit protocol and the track loop. The drives copy between
; themselves; the C64 sends one command per track and reads the result.
;
; Bit protocol (C64 -> drives): the C64 toggles CLK, DATA carries the bit
; (low = 1). Drives -> C64: the C64 toggles CLK with DATA released, the
; drive answers on DATA (low = 1). Every edge waits long enough for the
; slowest drive loop; a stall on the C64 side only makes it slower. ATN is
; never used.
;
; While the drives work they hold DATA low (and use both lines for their
; own bursts); both lines released for two whole frames = all done.

LISTEN  = $ffb1
SECOND  = $ff93
CIOUT   = $ffa8
UNLSN   = $ffae
STATUS  = $90

RESULT  = $02f0         ; for tests: 0 busy/idle, 1 done, 2 done with errors,
                        ; 3 stopped, $80+ = could not start

OP_INIT = 1
OP_COPY = 2
OP_QUIT = 3
RETRIES = 3

; copy states
CS_OFF   = 0
CS_INIT  = 1            ; INIT sent, waiting
CS_TRACK = 2            ; COPY sent, waiting

; ----------------------------------------------------------------- start ---
; GO pressed: check the setup, upload the drive code, send INIT.
!zone cp_start
cp_start
        lda #0
        sta RESULT
        sta stopreq
        sta errs
        lda mode
        beq +
        lda #7                  ; "not yet"
        jsr show_msg
        lda #SFX_ERROR
        jmp sound
+       lda srcdrv
        cmp dstdrv
        bne +
        lda #8                  ; "source = target"
        jsr show_msg
        lda #SFX_ERROR
        jmp sound
+       lda #4                  ; "starting drives"
        jsr show_msg
        lda $dd00
        and #$07
        sta base
        lda #0
        sta clk
        ; both drives there?
        lda srcdrv
        jsr present
        bcs .nodrv
        lda dstdrv
        jsr present
        bcs .nodrv
        ; bootstrap into both, then start both
        lda srcdrv
        jsr mw_boot
        lda dstdrv
        jsr mw_boot
        lda srcdrv
        jsr me_boot
        lda dstdrv
        jsr me_boot
        ; the bootstraps wait for ~30 ms of silence
        ldy #80
        jsr wait_ms
        jsr upload
        ldy #20
        jsr wait_ms
        lda #OP_INIT
        jsr command
        lda #CS_INIT
        sta cstate
        lda #1
        sta run
        rts
.nodrv  sta tmp                 ; device number
        lda #5                  ; "drive nn not present"
        jsr show_msg
        lda tmp
        ldx #6
        jsr msg_number
        lda #$81
        sta RESULT
        lda #SFX_ERROR
        jmp sound

; A = device: C set when nothing answers
!zone present
present sta tmp
        lda #0
        sta STATUS
        lda tmp
        jsr LISTEN
        lda #$6f
        jsr SECOND
        jsr UNLSN
        lda STATUS
        asl                     ; bit 7: device not present
        lda tmp
        rts

; A = device: M-W the bootstrap to $0700 in 32-byte pieces
!zone mw_boot
mw_boot sta dev
        lda #0
        sta bofs
-       lda dev
        jsr LISTEN
        lda #$6f
        jsr SECOND
        lda #'M'
        jsr CIOUT
        lda #'-'
        jsr CIOUT
        lda #'W'
        jsr CIOUT
        lda bofs
        jsr CIOUT               ; address low ($0700 + offset)
        lda #$07
        jsr CIOUT
        lda #32
        jsr CIOUT
        lda #32
        sta cidx
--      ldx bofs
        lda bootcode,x
        jsr CIOUT
        inc bofs
        dec cidx
        bne --
        jsr UNLSN
        lda bofs
        cmp #192
        bcc -
        rts

!zone me_boot
me_boot sta dev
        jsr LISTEN
        lda #$6f
        jsr SECOND
        lda #'M'
        jsr CIOUT
        lda #'-'
        jsr CIOUT
        lda #'E'
        jsr CIOUT
        lda #$00
        jsr CIOUT
        lda #$07
        jsr CIOUT
        jmp UNLSN

; drive images to the bootstraps: source image for the source drive,
; target image for the target drive, then the end mark
!zone upload
upload  lda #$b5
        jsr sendb
        lda srcdrv
        ldx #0
        jsr segment
        lda dstdrv
        ldx #1
        jsr segment
        lda #0
        jmp sendb

; A = device, X = image (0 source, 1 target)
!zone segment
segment pha
        lda img_lo,x
        sta cptr
        lda img_hi,x
        sta cptr+1
        lda img_len_lo,x
        sta cnt16
        lda img_len_hi,x
        sta cnt16+1
        lda img_at_hi,x
        sta tmp2
        lda img_at_lo,x
        sta tmp
        pla
        jsr sendb               ; device
        lda tmp
        jsr sendb               ; address
        lda tmp2
        jsr sendb
        lda cnt16
        jsr sendb               ; length
        lda cnt16+1
        jsr sendb
-       ldy #0
        lda (cptr),y
        jsr sendb
        inc cptr
        bne +
        inc cptr+1
+       lda cnt16
        bne +
        dec cnt16+1
+       dec cnt16
        lda cnt16
        ora cnt16+1
        bne -
        rts

img_lo     !byte <srcimg, <tgtimg
img_hi     !byte >srcimg, >tgtimg
img_len_lo !byte <SRC_LEN, <TGT_LEN
img_len_hi !byte >SRC_LEN, >TGT_LEN
img_at_lo  !byte $92, $7c          ; load addresses: keep in step with dcommon.asm
img_at_hi  !byte $01, $01

; Y = milliseconds (busy wait, interrupts keep running)
!zone wait_ms
wait_ms ldx #197
-       dex
        bne -
        dey
        bne wait_ms
        rts

; -------------------------------------------------------------- protocol ---
; A = op: 8-byte command to all drives
!zone command
command sta cbuf
        lda srcdrv
        sta cbuf+1
        lda dstdrv
        sta cbuf+2
        lda track
        sta cbuf+3
        lda #RETRIES
        sta cbuf+4
        lda id
        sta cbuf+5
        lda id+1
        sta cbuf+6
        lda #0
        sta cbuf+7
        ldx #0
-       lda cbuf,x
        stx cidx
        jsr sendb
        ldx cidx
        inx
        cpx #8
        bne -
        ldy #2                  ; the drives pull DATA before we look
        jsr wait_ms
        lda #0
        sta busy
        sta quiet
        sta samples
        rts

; A -> drives, LSB first
!zone sendb
sendb   sta sbyte
        ldx #8
-       lda clk
        eor #$10
        sta clk
        lsr sbyte
        bcc +
        ora #$20                ; DATA low = 1
+       ora base
        sta $dd00
        jsr edge_wait
        dex
        bne -
        lda base                ; release DATA, CLK as it is
        ora clk
        sta $dd00
        rts

; one bit from a drive: next edge, wait, DATA low = 1 -> C
!zone recvbit
recvbit lda clk
        eor #$10
        sta clk
        ora base
        sta $dd00
        jsr edge_wait
        lda $dd00
        eor #$80
        asl
        rts

!zone recvb
recvb   ldx #8
-       jsr recvbit
        ror sbyte
        dex
        bne -
        lda sbyte
        rts

; long enough for the slowest drive loop between two edges
!zone edge_wait
edge_wait
        ldy #14
-       dey
        bne -
        rts

; 8 bytes from the source + release edge, 8 from the target + release edge
!zone reply
reply   ldx #0
-       stx cidx
        jsr recvb
        ldx cidx
        sta rbuf,x
        inx
        cpx #8
        bne +
        stx cidx
        jsr recvbit             ; release edge
        ldx cidx
+       cpx #16
        bne -
        jsr recvbit
        rts

; ------------------------------------------------------------ per frame ---
; called from ui_frame
!zone cp_tick
cp_tick lda cstate
        bne +
        rts
+       lda busy
        beq +
        lda #0
        sta busy
        sta quiet
        sta samples
        rts
+       lda samples             ; lines released over a long enough stretch?
        cmp #200
        bcs +
        rts
+       lda #0
        sta samples
        inc quiet
        lda quiet
        cmp #2
        bcs +
        rts
+       jsr reply
        lda cstate
        cmp #CS_INIT
        beq .init
        ; track done
        ldx track
        lda rbuf+1              ; bad sectors on the source
        beq +
        cmp #9
        bcc ++
        lda #9
++      clc
        adc #K_ERR1 - 1
        inc errs
        ldy #GRID_SRC
        jsr set_cell
        lda #SFX_ERROR
        jsr sound
        jmp .dst
+       lda #K_OK
        ldy #GRID_SRC
        jsr set_cell
.dst    ldx track
        lda rbuf+9              ; blocks the target could not write
        beq +
        cmp #9
        bcc ++
        lda #9
++      clc
        adc #K_ERR1 - 1
        inc errs
        ldy #GRID_DST
        jsr set_cell
        jmp .next
+       lda #K_OK
        ldy #GRID_DST
        jsr set_cell
.next   lda stopreq
        beq +
        jmp .stop
+       lda track
        cmp tend
        bcc +
        jmp .fin
+
        inc track
        jmp .go
.init   lda rbuf
        cmp #1
        beq +
        lda #9                  ; source unreadable
        ldx #$82
        jmp .fail
+       lda rbuf+8
        cmp #1
        beq +
        lda #10                 ; target write protected
        ldx #$83
        jmp .fail
+       lda rbuf+1
        sta id
        lda rbuf+2
        sta id+1
        lda tstart
        sta track
.go     ldx track
        lda #K_READ
        ldy #GRID_SRC
        jsr set_cell
        ldx track
        lda #K_WRITE
        ldy #GRID_DST
        jsr set_cell
        lda #1                  ; "copying track nn"
        jsr show_msg
        lda track
        ldx #14
        jsr msg_number
        lda #OP_COPY
        jsr command
        lda #CS_TRACK
        sta cstate
        rts
.fin    lda #OP_QUIT
        jsr command
        lda #0
        sta cstate
        sta run
        lda errs
        bne +
        lda #1
        sta RESULT
        lda #2                  ; done
        jsr show_msg
        lda #SFX_DONE
        jmp sound
+       lda #2
        sta RESULT
        lda #6                  ; done with errors
        jsr show_msg
        lda #SFX_ERROR
        jmp sound
.stop   lda #OP_QUIT
        jsr command
        lda #0
        sta cstate
        sta run
        lda #3
        sta RESULT
        lda #3                  ; stopped
        jsr show_msg
        lda #SFX_STOP
        jmp sound
.fail   stx RESULT
        pha
        lda #OP_QUIT
        jsr command
        lda #0
        sta cstate
        sta run
        pla
        jsr show_msg
        lda #SFX_ERROR
        jmp sound

; --------------------------------------------------------------- data ---
cstate  !byte 0
stopreq !byte 0
errs    !byte 0
base    !byte 0
clk     !byte 0
busy    !byte 0
quiet   !byte 0
samples !byte 0
track   !byte 0
id      !byte 0, 0
dev     !byte 0
bofs    !byte 0
cidx    !byte 0
sbyte   !byte 0
cnt16   !word 0
cbuf    !fill 8, 0
rbuf    !fill 16, 0

bootcode
        !binary "boot.bin"
BOOT_LEN = * - bootcode
        !fill 192 - BOOT_LEN, 0

srcimg  !binary "dsrc.bin"
SRC_LEN = * - srcimg
tgtimg  !binary "dtgt.bin"
TGT_LEN = * - tgtimg
