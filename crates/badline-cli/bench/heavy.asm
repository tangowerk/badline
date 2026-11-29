; badline heavy bench scenario (own code, MIT/Apache like the repo).
; acme -f cbm -o heavy.prg heavy.asm
; Text screen with bad lines, 8 sprites re-positioned 4× per frame (32 sprites,
; sprite DMA in most lines), raster IRQ every 8 lines changing colours, three SID
; voices driven by a small per-frame "music" routine, main loop reading OSC3.
            *=$0801
            !word bend, 10
            !byte $9e
            !text "2061", 0
bend:       !word 0

            sei
            lda #$35            ; KERNAL/BASIC out, I/O in
            sta $01
            lda #$7f
            sta $dc0d
            sta $dd0d
            lda $dc0d
            lda $dd0d
; screen + colour RAM pattern
            ldx #0
-           txa
            sta $0400,x
            sta $0500,x
            sta $0600,x
            sta $06e8,x
            and #$0f
            sta $d800,x
            sta $d900,x
            sta $da00,x
            sta $dae8,x
            inx
            bne -
; sprite data at $2000-$203f (pointer $80): checkerboard
            ldx #63
-           txa
            and #1
            beq +
            lda #$aa
            bne ++
+           lda #$55
++          sta $2000,x
            dex
            bpl -
            ldx #7
-           lda #$80
            sta $07f8,x
            txa
            sta $d027,x          ; colours
            dex
            bpl -
            lda #$ff
            sta $d015
            lda #$0f
            sta $d01c            ; 4 multicolour
            lda #$33
            sta $d01d            ; some X-expanded
            lda #$c0
            sta $d017
            lda #0
            sta $d010
            ldx #0
            ldy #0
-           tya
            sta $d000,x          ; X = 24 + 36*n
            clc
            adc #36
            tay
            inx
            inx
            cpx #16
            bne -
; SID
            lda #$0f
            sta $d418
            lda #$07
            sta $d417
            lda #$40
            sta $d416
            lda #$11
            sta $d405
            sta $d40c
            sta $d413
            lda #$a9
            sta $d406
            sta $d40d
            sta $d414
            lda #$08
            sta $d403
            sta $d40a
; raster IRQ
            lda #<irq
            sta $fffe
            lda #>irq
            sta $ffff
            lda #$1b
            sta $d011
            lda #$30
            sta $d012
            sta line
            lda #1
            sta $d01a
            sta $d019
            cli
main:       lda $d41b            ; OSC3 (forces SID catch-up)
            eor $d41c
            sta $0427
            inc $0426
            jmp main

irq:        pha
            txa
            pha
            tya
            pha
            lda line
            lsr
            lsr
            lsr
            sta $d021
            eor #$0f
            sta $d020
            ; every 48 lines: move all sprites down (multiplex)
            lda line
            and #$0f
            bne nomux
            lda line
            clc
            adc #4
            ldx #14
-           sta $d001,x
            dex
            dex
            bpl -
nomux:      lda line
            clc
            adc #8
            cmp #$f8
            bcc +
            jsr music
            lda #$30
+           sta line
            sta $d012
            lda #$ff
            sta $d019
            pla
            tay
            pla
            tax
            pla
            rti

music:      inc frame
            lda frame
            ldx #0
            jsr voice
            lda frame
            asl
            ldx #7
            jsr voice
            lda frame
            lsr
            ldx #14
            jsr voice
            ; filter sweep
            lda frame
            sta $d416
            ; sprite X wobble
            lda frame
            and #$3f
            sta $d00e
            rts

; A = phase, X = voice register offset
voice:      sta tmp
            sta $d401,x          ; freq hi
            eor #$5a
            sta $d400,x
            lda tmp
            and #$1f
            bne +
            ; new note: retrigger with a waveform from the phase
            lda tmp
            and #$60
            ora #$10
            sta $d404,x          ; gate off
            ora #$01
            sta $d404,x          ; gate on
+           lda tmp
            sta $d402,x          ; pulse width
            rts

line:       !byte 0
frame:      !byte 0
tmp:        !byte 0
