; Noise writeback probe for M6b (own code). Generated per run by `cargo xtask u64-waves
; noise`: BASE (SID address) and RESET (frames the test bit is held to fill the noise
; register with 1s; 6581 ~1 s, 8580 ~10 s) are filled in before acme runs.
; For every pair X, Y of waveforms with noise ($8x-$Fx): fill the register, select X
; with the test bit, release it into Y, then force 10 single shifts with pure noise
; (test on/off) and read OSC3 after each. Same write sequence as the wb_testsuite
; in VICE testprogs (frequency 0, pulse width 0).
; Results: $C000 + 16 * (8 * x + y): sanity read (all ones expected) + 10 reads.
; Screen off, interrupts off. Done flag: $02 = $A5.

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
        sta BASE+$10
        sta BASE+$11
        sta BASE+$13
        sta BASE+$14
        lda #<$c000
        sta $fb
        lda #>$c000
        sta $fc
        lda #0
        sta pair
next:
        ; X = $88 | (pair >> 3) << 4, Y = $80 | (pair & 7) << 4
        lda pair
        and #$38
        asl
        ora #$88
        sta wx
        lda pair
        and #$07
        asl
        asl
        asl
        asl
        ora #$80
        sta wy
        ; fill the noise register: test bit held RESET frames
        lda #$08
        sta BASE+$12
        lda #<RESET
        sta cnt
        lda #>RESET
        sta cnt+1
wait:   bit $d011
        bpl wait
w2:     bit $d011
        bmi w2
        lda cnt
        bne +
        dec cnt+1
+       dec cnt
        lda cnt
        ora cnt+1
        bne wait
        lda #0
        sta BASE+$0e
        sta BASE+$0f
        lda #$88
        sta BASE+$12
        ldy #0
        lda BASE+$1b
        sta ($fb),y
        lda wx
        sta BASE+$12
        lda wy
        sta BASE+$12
        ldy #1
loop:   lda #$88
        sta BASE+$12
        lda #$80
        sta BASE+$12
        lda BASE+$1b
        sta ($fb),y
        iny
        cpy #11
        bne loop
        clc
        lda $fb
        adc #16
        sta $fb
        bcc +
        inc $fc
+       inc pair
        lda pair
        cmp #64
        beq done
        jmp next
done:
        lda #$a5
        sta $02
        jmp *

pair:   !byte 0
wx:     !byte 0
wy:     !byte 0
cnt:    !word 0
