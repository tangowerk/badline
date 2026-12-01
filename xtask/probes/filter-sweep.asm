; Filter sweep probe for M6c (own code). Voice 1 of the SID at BASE plays white
; noise (freq $FFFF: the LFSR shifts every 16 cycles, ~61.6 kHz) at sustain SUSTAIN;
; the segment table (filled in by `cargo xtask u64-filter`) sets FC/RES/FILT/MODE/VOL
; for FRAMES frames each. Start and end are marked by a 1 kHz sawtooth on voice 2
; (filter off, 25 frames) so the analysis can find the segment grid and the exact
; stream rate. Screen off, interrupts off. Done flag: $02 = $A5.
;
; Placeholders: BASE, SUSTAIN (0-15), FRAMES, NSEG (segments), TABLE (byte lines:
; fc_lo, fc_hi, res_filt, mode_vol per segment).

ptr = $fb
cnt = $fd
cntl = $fe
cnth = $ff

* = $0801
!byte $0b,$08,$0a,$00,$9e,$32,$30,$36,$31,$00,$00,$00
* = $080d
        sei
        lda #$7f
        sta $dc0d
        sta $dd0d
        lda $dc0d
        lda $dd0d
        lda #0
        sta $d011
        ldx #$18
clr:    sta BASE,x
        dex
        bpl clr
        lda #$0f
        sta BASE+$18
        lda #250           ; settle (the U64 stream starts late)
        jsr frames
        jsr marker
        ; voice 1: noise, attack 0, sustain SUSTAIN, release 0
        lda #$ff
        sta BASE+$00
        sta BASE+$01
        lda #SUSTAIN*16
        sta BASE+$06
        lda #$81
        sta BASE+$04
        lda #<table
        sta ptr
        lda #>table
        sta ptr+1
        lda #<NSEG
        sta cntl
        lda #>NSEG
        sta cnth
seg:    ldy #0
        lda (ptr),y
        sta BASE+$15
        iny
        lda (ptr),y
        sta BASE+$16
        iny
        lda (ptr),y
        sta BASE+$17
        iny
        lda (ptr),y
        sta BASE+$18
        lda #FRAMES
        jsr frames
        clc
        lda ptr
        adc #4
        sta ptr
        bcc +
        inc ptr+1
+       lda cntl
        bne +
        dec cnth
+       dec cntl
        lda cntl
        ora cnth
        bne seg
        lda #$80           ; voice 1 gate off (release 0)
        sta BASE+$04
        lda #0
        sta BASE+$17
        lda #$0f
        sta BASE+$18
        lda #10
        jsr frames
        jsr marker
        lda #$a5
        sta $02
        jmp *

; 1 kHz sawtooth on voice 2, filter off, 25 frames, then 10 frames of silence.
marker: lda #$84
        sta BASE+$07
        lda #$42
        sta BASE+$08
        lda #$f0
        sta BASE+$0d
        lda #$21
        sta BASE+$0b
        lda #25
        jsr frames
        lda #$20
        sta BASE+$0b
        lda #10
        jmp frames

; wait A frames (raster line 256 edge)
frames: sta cnt
fw1:    bit $d011
        bpl fw1
fw2:    bit $d011
        bmi fw2
        dec cnt
        bne fw1
        rts

table:
TABLE
