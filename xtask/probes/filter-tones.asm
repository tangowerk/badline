; Listening-test tones for M6c (own code): voice 1 of the SID at $D400 at sustain 15,
; volume 15, through the filter modes while FC sweeps 0 → 2000 in steps of 10 per frame
; (200 frames = 4 s per segment). Segments: sawtooth 110 Hz unfiltered (100 frames),
; LP RES 0, LP RES 15, BP RES 15, HP RES 15, pulse 220 Hz LP RES 8, noise LP RES 15.
; Silence (gate off, 25 frames) between segments. Screen and interrupts off.
; Done flag: $02 = $A5. Build: acme -f cbm -o filter-tones.prg filter-tones.asm

fc = $fb                ; 16-bit FC 0..2047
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
        ldx #5              ; settle 5 × 250 frames (the U64 stream starts up to
-       lda #250            ; ~18 s late)
        jsr frames
        dex
        bne -
        lda #$f0            ; sustain 15, release 0
        sta $d406
        lda #$00
        sta $d405
        lda #$08            ; pulse width 50 %
        sta $d403
        lda #0
        sta seg
next:   ldx seg
        cpx #NSEG
        beq done
        lda flo,x
        sta $d400
        lda fhi,x
        sta $d401
        lda filt,x
        sta $d417
        lda mode,x
        sta $d418
        lda #0
        sta fc
        sta fc+1
        jsr setfc
        lda wave,x
        sta $d404           ; gate on
        lda len,x
        sta n
loop:   jsr frame
        ldx seg
        lda sweep,x
        beq nosw
        clc
        lda fc
        adc #10
        sta fc
        bcc +
        inc fc+1
+       jsr setfc
nosw:   dec n
        bne loop
        ldx seg
        lda wave,x
        and #$fe
        sta $d404           ; gate off
        lda #25
        jsr frames
        inc seg
        jmp next
done:   lda #$a5
        sta $02
        jmp *

setfc:  lda fc
        and #7
        sta $d415
        lda fc+1
        sta n+1
        lda fc
        lsr n+1
        ror
        lsr n+1
        ror
        lsr n+1
        ror
        sta $d416
        rts

frames: sta n+1
-       jsr frame
        dec n+1
        bne -
        rts

frame:  lda $d012
        cmp #$80
        bne frame
-       lda $d012
        cmp #$80
        beq -
        rts

NSEG = 7
;          ref   LP0   LP15  BP15  HP15  P-LP8 N-LP15
flo:  !byte $51,  $51,  $51,  $51,  $51,  $a2,  $00
fhi:  !byte $07,  $07,  $07,  $07,  $07,  $0e,  $40
wave: !byte $21,  $21,  $21,  $21,  $21,  $41,  $81
filt: !byte $00,  $01,  $f1,  $f1,  $f1,  $81,  $f1
mode: !byte $0f,  $1f,  $1f,  $2f,  $4f,  $1f,  $1f
sweep: !byte 0,   1,    1,    1,    1,    1,    1
len:  !byte 100,  200,  200,  200,  200,  200,  200
