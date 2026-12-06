; badline snapshot cartridge (#58): restores a C64 memory snapshot from an
; EasyFlash image. Assembled into bank 0 ROMH (8K at $E000, Ultimax boot):
;   acme -f plain -o snapcart.bin snapcart.asm
; Layout of the image (built by badline-cli/src/snapcart.rs):
;   bank 0 ROML $8000: data block (offsets below), bank 0 ROMH: this code
;   banks 1-4: RAM $0000-$FFFF, 16K per bank (ROML = first 8K, ROMH = second)
; The RTI frame and the final stub (cart off, $00/$01, A/X/Y, RTI) are already
; part of the RAM image, on the stack page below the program's stack pointer.

COLOR   = $8000         ; 1024 bytes colour RAM
VIC     = $8400         ; $D000-$D02E
SID     = $8440         ; $D400-$D418
CIA1    = $8460         ; see cia_restore
CIA2    = $8480
FINAL_S = $84a0         ; stack pointer for the stub's RTI
STUB    = $84a1         ; stub address (lo, hi)

EF_BANK = $de00
EF_MODE = $de02
MODE_ULTIMAX = $05
MODE_16K     = $07
TRAMP   = $0200         ; $D000-$DFFF copy runs from RAM (I/O must be off)

        * = $e000

reset   sei
        cld
        ldx #$ff
        txs
        lda #$2f
        sta $00
        lda #$37
        sta $01
        ldx #0
-       lda copier_src,x
        sta $df00,x
        lda tramp_src,x
        sta TRAMP,x
        inx
        bne -
        jmp $df00

; --- restore the chips (Ultimax, bank 0: data at $8000) -----------------------
regs    ldx #0
-       lda COLOR,x
        sta $d800,x
        lda COLOR+$100,x
        sta $d900,x
        lda COLOR+$200,x
        sta $da00,x
        lda COLOR+$300,x
        sta $db00,x
        inx
        bne -
        ldx #0
-       cpx #$19
        beq +
        cpx #$1e
        beq +
        cpx #$1f
        beq +
        lda VIC,x
        sta $d000,x
+       inx
        cpx #$2f
        bne -
        lda #$ff
        sta $d019
        ldx #$18
-       lda SID,x
        sta $d400,x
        dex
        bpl -

!macro cia_restore .base, .d {
        lda #$7f
        sta .base+$0d
        lda #0
        sta .base+$0e
        sta .base+$0f
        lda .d+0
        sta .base+0
        lda .d+1
        sta .base+1
        lda .d+2
        sta .base+2
        lda .d+3
        sta .base+3
        lda .d+18       ; TOD: hours stop the clock, tenths start it
        sta .base+$0b
        lda .d+17
        sta .base+$0a
        lda .d+16
        sta .base+$09
        lda .d+15
        sta .base+$08
        lda .d+4        ; counters via the latch + force load
        sta .base+4
        lda .d+5
        sta .base+5
        lda .d+8
        sta .base+6
        lda .d+9
        sta .base+7
        lda #$10
        sta .base+$0e
        sta .base+$0f
        lda .d+12
        and #$ef
        sta .base+$0e
        lda .d+13
        and #$ef
        sta .base+$0f
        lda .d+6        ; then the real latches (counters keep running)
        sta .base+4
        lda .d+7
        sta .base+5
        lda .d+10
        sta .base+6
        lda .d+11
        sta .base+7
        lda .base+$0d   ; drop flags raised meanwhile
}
        +cia_restore $dc00, CIA1
        +cia_restore $dd00, CIA2
        lda CIA1+14
        ora #$80
        sta $dc0d
        lda CIA2+14
        ora #$80
        sta $dd0d
        ldx FINAL_S
        txs
        jmp (STUB)

nmi     rti

; --- copier, runs at $DF00 (EasyFlash RAM, visible in every mode) -------------
copier_src
!pseudopc $df00 {
        lda #MODE_16K
        sta EF_MODE
        lda #1
        sta bank
bankloop
        lda bank
        sta EF_BANK
        sec
        sbc #1
        asl
        asl
        asl
        asl
        asl
        asl
        sta dst+2
        lda #$80
        sta src+2
pageloop
        lda dst+2
        cmp #>TRAMP
        beq skip
        and #$f0
        cmp #$d0
        beq skip
        ldx #0
        lda dst+2
        bne src
        ldx #2          ; $00/$01 come last, from the stub
src     lda $8000,x
dst     sta $0000,x
        inx
        bne src
skip    inc src+2
        inc dst+2
        lda src+2
        cmp #$c0
        bne pageloop
        inc bank
        lda bank
        cmp #5
        bne bankloop
        lda #4          ; $D000-$DFFF: bank 4 ROML $9000-$9FFF
        sta EF_BANK
        jmp TRAMP
back    lda #1          ; page 2 from bank 1 $8200
        sta EF_BANK
        ldx #0
-       lda $8200,x
        sta TRAMP,x
        inx
        bne -
        lda #0
        sta EF_BANK
        lda #MODE_ULTIMAX
        sta EF_MODE
        jmp regs
bank    !byte 0
}

tramp_src
!pseudopc TRAMP {
        lda #$33        ; RAM writes under the character ROM, ROML still at $8000
        sta $01
        ldx #0
t1      lda $9000,x
t2      sta $d000,x
        inx
        bne t1
        inc t1+2
        inc t2+2
        lda t2+2
        cmp #$e0
        bne t1
        lda #$37
        sta $01
        jmp back
}
        !fill copier_src + 256 - *, 0  ; both copied as 256-byte blocks
        !fill $fffa - *, $ff
        !word nmi, reset, nmi
