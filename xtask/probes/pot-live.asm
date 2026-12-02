; Live POT probe (M6d S3, own code): samples both control ports while KC moves the
; devices (paddles in port 1, 1351 in port 2). The border colour shows the phase
; (screen off, 1250 frames = 25 s each):
;   0 black  hands off            1 red    paddle A: full left, full right, back
;   2 green  paddle B the same    3 blue   paddle buttons A, B a few times
;   4 yellow mouse slowly right, left, up, down   5 purple mouse fast + clicks
;   6 white  hands off
; One sample every 2 frames (port 1 selected for a frame, then port 2), 8 bytes from
; $2000: POTX1, POTY1, $DC01, POTX2, POTY2, $DC00, phase, $D012 low of the read.
; $02 = $A5 when done. Build: acme -f cbm -o pot-live.prg pot-live.asm
ptr = $fb
phase = $fd
cnt = $fe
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
        sta phase
        sta ptr
        lda #$20
        sta ptr+1
        lda #$0b            ; screen off: no bad lines, border colour fills the screen
        sta $d011
        lda #$c0
        sta $dc02           ; PA6/PA7 outputs, PA0-5 inputs
nextph: ldx phase
        lda colors,x
        sta $d020
        lda #<625           ; samples per phase (25 s)
        sta cnt
        lda #>625
        sta cnt+1
sample: lda #$40            ; port 1
        sta $dc00
        jsr frame
        ldy #0
        lda $d419
        sta (ptr),y
        iny
        lda $d41a
        sta (ptr),y
        iny
        lda $dc01
        sta (ptr),y
        lda #$80            ; port 2
        sta $dc00
        jsr frame
        ldy #3
        lda $d419
        sta (ptr),y
        iny
        lda $d41a
        sta (ptr),y
        iny
        lda $dc00
        sta (ptr),y
        iny
        lda phase
        sta (ptr),y
        iny
        lda $d012
        sta (ptr),y
        clc
        lda ptr
        adc #8
        sta ptr
        bcc +
        inc ptr+1
+       lda cnt
        bne +
        dec cnt+1
+       dec cnt
        lda cnt
        ora cnt+1
        bne sample
        inc phase
        lda phase
        cmp #7
        bne nextph
        lda #$7f
        sta $dc00
        lda #$1b
        sta $d011
        lda #$a5
        sta $02
        jmp *

colors: !byte 0, 2, 5, 6, 7, 4, 1

; wait for the next raster line 0 (line 256 also reads $D012 = 0: check bit 8)
frame:
-       lda $d012
        bne -
        lda $d011
        bmi -
-       lda $d012
        beq -
        rts
