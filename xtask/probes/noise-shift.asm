; Noise shift timing probe for M6b S2 (own code), after VICE noise_writeback_test2.
; For start control S in ($08, $88) and delay d = 0..15 cycles: fill the noise
; register (test bit held ~0.3 s), select $90 (triangle + noise, test off, freq 0),
; set freq $FFFF, wait d cycles, read OSC3 -> $C000 + 16 * s + d.
; Voice 3 of the SID at BASE (placeholder). Screen off, interrupts off.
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
        sta BASE+$10
        sta BASE+$11
        sta BASE+$13
        sta BASE+$14
        lda #0
        sta sidx
outer:  lda #0
        sta dly
inner:  ; fill: test bit with the start control, ~0.3 s
        lda #0
        sta BASE+$0e
        sta BASE+$0f
        ldx sidx
        lda starts,x
        sta BASE+$12
        ldy #60
w0:     ldx #0
w1:     dex
        bne w1
        dey
        bne w0
        ; delay slide target: jump into the nop/bit slide (dly cycles)
        lda dly
        lsr
        tax
        lda slide_lo,x      ; pairs of cycles: entry for floor(d/2) nops
        sta jp+1
        lda dly
        and #1
        sta odd
        jmp tstart
!align 255, 0
tstart: lda #$90
        sta BASE+$12        ; release into triangle + noise
        lda #$ff
        ldx #$ff
        sta BASE+$0e
        stx BASE+$0f        ; freq $FFFF from here
        lda odd             ; 3 cycles (zp would be 3; abs = 4 – fixed overhead)
        beq even
        bit $ea             ; odd: +3 instead of +2 below
        jmp jp
even:   nop
        nop
jp:     jmp slide
        ; slide: 7 nops; entering at slide + k skips k nops
slide:  nop
        nop
        nop
        nop
        nop
        nop
        nop
        lda BASE+$1b
        ldx sidx
        ldy dly
        cpx #0
        beq s0
        sta $c010,y
        jmp nx
s0:     sta $c000,y
nx:     inc dly
        lda dly
        cmp #16
        beq +
        jmp inner
+       inc sidx
        lda sidx
        cmp #2
        beq done
        jmp outer
done:   lda #$a5
        sta $02
        jmp *

starts: !byte $08, $88
; entry points: floor(d/2) cycles pairs -> skip (7 - floor(d/2)) nops
slide_lo:
        !byte <(slide+7), <(slide+6), <(slide+5), <(slide+4)
        !byte <(slide+3), <(slide+2), <(slide+1), <(slide+0)
sidx:   !byte 0
dly:    !byte 0
odd:    !byte 0
