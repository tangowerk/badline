; BAD-COPY drive bootstrap (own code, MIT/Apache-2.0). Written to $0700 of
; each drive with M-W and started with M-E. Mirrors ATN into the ATN
; acknowledge while the C64 still talks to the other drive, waits until the
; bus has been quiet for ~40 ms, then takes the drive images from the C64's
; clocked bit protocol (CLK edge per bit, DATA = bit, LSB first):
;   $b5, then segments [device, address lo/hi, length lo/hi, bytes],
;   device 0 ends the stream and starts the first own segment.
; Segments for other devices are read and dropped, so both drives leave the
; stream at the same moment.
; Build: acme -f plain -o boot.bin boot.asm

!cpu 6502

IEC     = $1800
STACK   = $6d           ; $0100-$016d is free in both drive images

bdev    = $f0
bmine   = $f1
bptr    = $f2
bcnt    = $f4
blast   = $f6
bval    = $f7
entry   = $f8           ; start of the first segment for this drive

        * = $0700

boot    sei
        cld
        ldx #STACK
        txs
        lda $77                 ; DOS: listen address $20 + device
        and #$1f
        sta bdev
        lda #$00
        sta IEC
        sta entry+1
.quiet  ldy #10
        ldx #0
-       lda IEC
        bmi .atn
        and #$05
        bne .quiet
        dex
        bne -
        dey
        bne -
        lda IEC
        sta blast
        jsr bget
        cmp #$b5
        bne .quiet
.seg    jsr bget
        beq .run
        sta bmine
        jsr bget
        sta bptr
        jsr bget
        sta bptr+1
        jsr bget
        sta bcnt
        jsr bget
        sta bcnt+1
        lda bmine
        cmp bdev
        bne .data
        lda entry+1
        bne .data
        lda bptr
        sta entry
        lda bptr+1
        sta entry+1
.data   jsr bget
        ldy bmine
        cpy bdev
        bne +
        ldy #0
        sta (bptr),y
+       inc bptr
        bne +
        inc bptr+1
+       lda bcnt
        bne +
        dec bcnt+1
+       dec bcnt
        lda bcnt
        ora bcnt+1
        bne .data
        beq .seg
.run    jmp (entry)

; ATN asserted: acknowledge it like an idle DOS so the bus keeps working
.atn    lda #$10
        sta IEC
-       lda IEC
        bmi -
        lda #$00
        sta IEC
        jmp .quiet

bget    ldx #8
-       lda IEC
        tay
        eor blast
        and #$04
        beq -
        sty blast
        tya
        lsr
        ror bval
        dex
        bne -
        lda bval
        rts

!if * > $07c0 { !error "bootstrap longer than six M-W pieces" }
