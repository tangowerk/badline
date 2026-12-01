; SID digital-part probe for M6b S2 (own code). BASE = SID address, STEP = frames per
; read (placeholders).
; A) noise fill: run noise for a while (register holds 0s and 1s), then hold the test
;    bit and read OSC3 every STEP frames, 600 times -> how fast the bits fill with 1s.
;    Three runs with different start states: $C000, $C258, $C4B0 (600 bytes each).
; B) waveform 0 fade: pulse with pulse width 0 (OSC3 = $FF), then waveform 0 and read
;    OSC3 every STEP frames, 600 times -> $C800.
;    Then the same from sawtooth at a frozen accumulator (test bit off, freq 0) -> $CA58.
; Screen off, interrupts off, reads at raster line 256 (no DMA polling while running).
; Done flag: $02 = $A5.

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
        sta $d418
        sta $d438
        sta BASE+$10
        sta BASE+$11

        ; --- A: three noise fill runs
        lda #<$c000
        sta $fb
        lda #>$c000
        sta $fc
        lda #3
        sta runs
arun:   lda #0              ; test on: acc = 0
        sta BASE+$0e
        ldx runs
        lda freqs-1,x       ; different noise clock per run
        sta BASE+$0f
        lda #$80            ; noise runs for runs*10 frames
        sta BASE+$12
        lda runs
        asl
        sta t0
        asl
        asl
        adc t0
        jsr frames
        lda #$88            ; hold the test bit from here
        sta BASE+$12
        jsr read600
        dec runs
        bne arun

        ; --- B: waveform 0 fade from pulse ($FF)
        lda #0
        sta BASE+$0e
        sta BASE+$0f
        lda #$48
        sta BASE+$12
        lda #$40            ; pulse, pw 0: output high
        sta BASE+$12
        lda #5
        jsr frames
        lda #<$c800
        sta $fb
        lda #>$c800
        sta $fc
        lda #$00            ; waveform 0
        sta BASE+$12
        jsr read600

        ; --- B2: waveform 0 fade from sawtooth at acc $AA0000 (frozen, freq 0)
        lda #$08
        sta BASE+$12
        lda #$00
        sta BASE+$0e
        lda #$aa
        sta BASE+$0f        ; freq $AA00
        lda #$20
        sta BASE+$12        ; saw runs: after 256 cycles acc = $AA0000
        ldx #49             ; 2 + 49*5 + ... ~ 256 cycles, rough is fine
-       dex
        bne -
        lda #0
        sta BASE+$0f        ; freeze
        lda #5
        jsr frames
        lda #<$ca58
        sta $fb
        lda #>$ca58
        sta $fc
        lda BASE+$1b
        sta $cff0           ; saw value before the switch
        lda #$00
        sta BASE+$12
        jsr read600

        lda #$a5
        sta $02
        jmp *

; read OSC3 once per frame, 600 times, to ($fb)
read600:
        lda #<600
        sta cnt
        lda #>600
        sta cnt+1
        ldy #0
rl:     lda #STEP
        jsr frames
        lda BASE+$1b
        sta ($fb),y
        iny
        bne +
        inc $fc
+       lda cnt
        bne +
        dec cnt+1
+       dec cnt
        lda cnt
        ora cnt+1
        bne rl
        ; advance the pointer by the bytes written (y holds the low part)
        tya
        clc
        adc $fb
        sta $fb
        bcc +
        inc $fc
+       rts

; wait A frames
frames: sta fcnt
-       jsr frame1
        dec fcnt
        bne -
        rts

frame1:
-       bit $d011
        bpl -
-       bit $d011
        bmi -
        rts

runs:   !byte 0
t0:     !byte 0
fcnt:   !byte 0
cnt:    !word 0
freqs:  !byte $10, $40, $c0
