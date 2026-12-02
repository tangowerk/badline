; POT port-switch phase probe (M6d S3, own code): latency of a CIA1 PA6/PA7 port switch
; over all positions in the SID's 512-cycle POT grid. Devices stay still (paddle in
; port 1, 1351 in port 2 – any two different static values).
; A frame is 19656 cycles = 200 mod 512, so trial k (3 frames apart, 88 mod 512) lands
; on another grid phase; 64 trials cover the grid in 8-cycle steps.
; Per trial: the other port is selected for 2 frames, then at the frame edge the port
; is switched and POTY read 64 times every 16 cycles. A change = bit 7 differs from
; the first read (paddle B at 0 vs the 1351 at ≥ $80 – park them there; the 1351 jitter does not count).
;   $C000-$C03F: index of the first changed read (port 2 -> 1)
;   $C040-$C07F: the value at that index; $C080-$C0FF: the same for port 1 -> 2
;   $C100-$C1FF: first 4 raw reads of every trial (2 -> 1) for checks
;   $4000-$4FFF / $5000-$5FFF: all 64 reads of every trial (2 -> 1 / 1 -> 2)
; $02 = $A5 when done. Screen off, IRQs off.
trial = $fb
* = $0801
!byte $0b,$08,$0a,$00,$9e,$32,$30,$36,$31,$00,$00,$00
* = $080d
        sei
        lda #$7f
        sta $dc0d
        lda $dc0d
        lda #0
        sta $02
        lda #$0b
        sta $d011
        lda #$c0
        sta $dc02
        ; port 2 -> port 1
        lda #0
        sta trial
t21:    lda #$80
        sta $dc00
        jsr frame
        jsr frame
        jsr frame
        lda #$40
        sta $dc00
        jsr sample
        pha
        lda #$40
        jsr keep
        pla
        ldx trial
        sta $c040,x
        tya
        sta $c000,x
        txa
        asl
        asl
        tax
        ldy #0
-       lda buf,y
        sta $c100,x
        inx
        iny
        cpy #4
        bne -
        inc trial
        lda trial
        cmp #64
        bne t21
        ; port 1 -> port 2
        lda #0
        sta trial
t12:    lda #$40
        sta $dc00
        jsr frame
        jsr frame
        jsr frame
        lda #$80
        sta $dc00
        jsr sample
        pha
        lda #$50
        jsr keep
        pla
        ldx trial
        sta $c0c0,x
        tya
        sta $c080,x
        inc trial
        lda trial
        cmp #64
        bne t12
        lda #$7f
        sta $dc00
        lda #$1b
        sta $d011
        lda #$a5
        sta $02
        jmp *

; 64 reads of POTY every 16 cycles into buf; returns Y = first index whose bit 7
; differs from buf[0] (64 = none) and A = the value there
sample: ldx #0
-       lda $d41a           ; 4
        sta buf,x           ; 5
        inx                 ; 2
        cpx #64             ; 2
        bne -               ; 3 = 16 cycles
        ldy #1
-       lda buf,y
        eor buf
        bmi +
        iny
        cpy #64
        bne -
+       lda buf,y
        rts

; copy buf to A*256 + 64*trial (Y preserved)
keep:   sty $fe
        sta $fd
        lda trial
        lsr
        lsr
        clc
        adc $fd
        sta dst+2
        lda trial
        and #3
        asl
        asl
        asl
        asl
        asl
        asl
        sta dst+1
        ldy #0
-       lda buf,y
dst:    sta $4000,y
        iny
        cpy #64
        bne -
        ldy $fe
        rts

; wait for the next raster line 0 (line 256 also reads $D012 = 0: check bit 8)
frame:
-       lda $d012
        bne -
        lda $d011
        bmi -
-       lda $d012
        beq -
        rts

buf:    !fill 65, 0
