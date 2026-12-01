; POT probe (M6d S2, own code): static POTX/POTY per CIA1 PA6/PA7 port selection and
; the latency of a port switch. Results (C64 RAM):
;   $C000-$C007: POTX/POTY with PA6/PA7 = %01 (port 1), %10 (port 2), %11, %00
;   $C100-$C1FF: POTX read every 14 cycles after switching port 2 -> port 1
;   $C200-$C2FF: the same for port 1 -> port 2
;   $02 = $A5 when done. Screen off, IRQs off (cycle-exact read loops).
* = $0801
!byte $0b,$08,$0a,$00,$9e,$32,$30,$36,$31,$00,$00,$00
* = $080d
        sei
        lda #$7f
        sta $dc0d
        lda $dc0d
        lda #$0b            ; screen off: no bad lines
        sta $d011
        lda #$c0
        sta $dc02           ; PA6/PA7 outputs
        ldy #0
        ldx #0
stat:   lda sels,x
        sta $dc00
        lda #3
        jsr frames
        lda $d419
        sta $c000,y
        iny
        lda $d41a
        sta $c000,y
        iny
        inx
        cpx #4
        bne stat
        ; latency: port 2 -> port 1
        lda #$80
        sta $dc00
        lda #3
        jsr frames
        ldx #0
        lda #$40
        sta $dc00
l1:     lda $d419           ; 4
        sta $c100,x         ; 5
        inx                 ; 2
        bne l1              ; 3 = 14 cycles
        ; port 1 -> port 2
        lda #3
        jsr frames
        ldx #0
        lda #$80
        sta $dc00
l2:     lda $d419
        sta $c200,x
        inx
        bne l2
        lda #$7f
        sta $dc00
        lda #$1b
        sta $d011
        lda #$a5
        sta $02
        jmp *

sels:   !byte $40, $80, $c0, $00

; wait A frames (raster line 0 edges)
frames: sta $fd
fw1:    lda $d012
        bne fw1
fw2:    lda $d012
        beq fw2
        dec $fd
        bne fw1
        rts
