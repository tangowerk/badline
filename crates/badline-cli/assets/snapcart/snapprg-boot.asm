; badline snapshot program (#58), boot part: BASIC line + mover at $0801.
;   acme -f plain -o snapprg-boot.bin snapprg-boot.asm
; The PRG (built by badline-cli/src/snapcart.rs) is: this part (up to $08FF),
; the restore part (snapprg.asm, relocated) from $0900 in whole pages, then the
; block: the compressed memory image followed by the raw top of memory, which is
; moved so that it ends at $FFFF. Then the restore part is copied to its free
; pages (a run of one byte value in the snapshot) and decompresses everything.

        * = $0801
        !word line_end, 10
        !byte $9e
        !text "2061"
        !byte 0
line_end
        !word 0
        ; $080d
        jmp boot
p_src   !byte 0         ; $0810 first page of the block in the PRG
p_dst   !byte 0         ; $0811 first page of its destination (ends at $FFFF)
p_n     !byte 0         ; $0812 pages in the block
p_rdst  !byte 0         ; $0813 page of the restore part's destination
p_rn    !byte 0         ; $0814 pages of the restore part (source: $0900)

boot    sei
        lda #$7f
        sta $dc0d
        sta $dd0d
        lda $dc0d
        lda $dd0d
        lda #0
        sta $d01a
        sta $d015
        sta $d011       ; screen off: no bad lines, the restore runs faster
        lda #$ff
        sta $d019
        lda #$2f
        sta $00
        lda #$34        ; all RAM
        sta $01
        ; move the block up, last page first (the destination lies higher)
        lda p_src
        clc
        adc p_n
        sta cs+2
        dec cs+2
        lda p_dst
        clc
        adc p_n
        sta cd+2
        dec cd+2
        ldx p_n
        ldy #0
cs      lda $ff00,y
cd      sta $ff00,y
        iny
        bne cs
        dec cs+2
        dec cd+2
        dex
        bne cs
        ; the restore part to its pages
        lda p_rdst
        sta rd+2
        sta go+2
        ldx p_rn
rs      lda $0900,y
rd      sta $ff00,y
        iny
        bne rs
        inc rs+2
        inc rd+2
        dex
        bne rs
go      jmp $ff00
