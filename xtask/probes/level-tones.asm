; Level probe for the 8580 music-level question (M6d S1, own code): a 110 Hz sawtooth
; on 1, 2 or 3 voices of the SID at $D400 (same frequency, accumulators reset together
; – the voices add coherently), sustain 15, static filter settings, 100 frames per
; segment, 25 silent frames between. Compare chip and badline RMS per segment.
; Done flag $02 = $A5. Build: acme -f cbm -o level-tones.prg level-tones.asm
seg = $fd
n = $fe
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
        sta $02
        sta $d011
        ldx #$18
clr:    sta $d400,x
        dex
        bpl clr
        lda #$0f
        sta $d418
        ldx #5              ; settle 5 × 250 frames (late U64 stream)
-       lda #250
        jsr frames
        dex
        bne -
        ldx #0
vset:   lda #$51            ; 110 Hz
        sta $d400,x
        lda #$07
        sta $d401,x
        lda #$f0            ; sustain 15
        sta $d406,x
        lda #0
        sta $d405,x
        txa
        clc
        adc #7
        tax
        cpx #21
        bne vset
        lda #0
        sta seg
next:   ldx seg
        cpx #NSEG
        beq done
        lda fclo,x
        sta $d415
        lda fchi,x
        sta $d416
        lda filt,x
        sta $d417
        lda mode,x
        sta $d418
        ; test bit on the used voices, then sawtooth + gate together
        lda #$08
        sta $d404
        sta $d40b
        sta $d412
        lda voices,x
        tay
        lda #$21
        sta $d404           ; voice 1 always
        cpy #2
        bcc +
        sta $d40b
+       cpy #3
        bcc +
        sta $d412
+       lda #100
        jsr frames
        lda #$20
        sta $d404
        sta $d40b
        sta $d412
        lda #25
        jsr frames
        inc seg
        jmp next
done:   lda #$a5
        sta $02
        jmp *

frames: sta n
-       jsr frame
        dec n
        bne -
        rts
frame:  lda $d012
        cmp #$80
        bne frame
-       lda $d012
        cmp #$80
        beq -
        rts

NSEG = 10
;            1u    2u    3u    1LP15 3LP15 1M7   3M7   1LP0  3LP0  1vol8
voices: !byte 1,    2,    3,    1,    3,    1,    3,    1,    3,    1
filt:   !byte $00,  $00,  $00,  $f1,  $f7,  $f1,  $f7,  $01,  $07,  $00
mode:   !byte $0f,  $0f,  $0f,  $1f,  $1f,  $7f,  $7f,  $1f,  $1f,  $08
fclo:   !byte 0,    0,    0,    0,    0,    0,    0,    0,    0,    0
fchi:   !byte 0,    0,    0,    $20,  $20,  $20,  $20,  $80,  $80,  0
