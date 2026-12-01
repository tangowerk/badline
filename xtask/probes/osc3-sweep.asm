; OSC3 sweep probe for M6b (own code). Generated per run by `cargo xtask u64-waves`:
; the placeholders BASE, CTRL, FREQ, PWIDTH and the ;DELAY line are filled in before acme runs.
; Voice 3 of the SID at BASE runs waveform CTRL at frequency FREQ from a test-bit reset;
; OSC3 is read every 14 cycles (24 at a page change) into $1000-$4FFF (16384 reads).
; Screen off (no bad lines), interrupts off. Done flag: $02 = $A5.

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
        sta $d015
        sta $d418
        sta $d438
        lda #<PWIDTH       ; pulse width (0: pulse always high)
        sta BASE+$10
        lda #>PWIDTH
        sta BASE+$11
        lda #0
        sta BASE+$13
        sta BASE+$14
        lda #<FREQ
        sta BASE+$0e
        lda #>FREQ
        sta BASE+$0f
        lda #$08
        sta BASE+$12       ; test on
        ldx #0             ; hold the test bit ~0.2 s (noise register fills)
        ldy #0
-       dex
        bne -
        dey
        bne -
        jsr vbl
        lda #$08|CTRL
        sta BASE+$12
        ldx #0
        ldy #64
        lda #CTRL
        sta BASE+$12       ; test off: oscillator runs
;DELAY
l:      lda BASE+$1b
st:     sta $1000,x
        inx
        bne l
        inc st+2
        dey
        bne l
        lda #$a5
        sta $02
        jmp *
vbl:    bit $d011
        bpl vbl
-       bit $d011
        bmi -
        rts
