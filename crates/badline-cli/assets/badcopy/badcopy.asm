; BAD-COPY – track/sector disk copier for the 1541, shipped with badline.
; Own code (MIT/Apache-2.0). The look is a homage to the Amiga copier
; X-Copy; name, logo and graphics are our own.
;
; Build: python3 gfx.py && for f in boot dsrc dtgt; do
;        acme -f plain -o $f.bin $f.asm; done && acme -f cbm -o badcopy.prg badcopy.asm
;
; ui.asm holds the user interface (1351 mouse in port 1, joystick in port 2,
; keys, sounds), copy.asm the copy engine on the C64 side, boot.asm/dsrc.asm/
; dtgt.asm (+ dcommon.asm) the code that runs in the drives.
;
; Memory: $0400 screen, $2400 sprites, $3000 body character set, $3800
; header character set (both built at start from the mixed-case character
; ROM plus the custom glyphs from gfx.py), $4000 copy engine and drive images
; (copy.asm; loaded behind the main part and moved there at start). The main
; part must end below $2400.

!cpu 6502

SCREEN   = $0400
SPRITES  = $2400        ; sprite block 144
COPY_AT  = $4000        ; copy engine and drive images
CS_BODY  = $3000
CS_HEAD  = $3800

D018_HEAD = $1e         ; screen $0400, characters $3800
D018_BODY = $1c         ; screen $0400, characters $3000
SPLIT    = 102          ; raster line inside the blank row 6

src     = $fb
dst     = $fd
cnt     = $f9

        * = $0801
        !word basic_end, 2026
        !byte $9e       ; SYS
        !text "2061"
        !byte 0
basic_end
        !word 0

start   sei
        ; the copy engine to COPY_AT (before the sprites cover its load area)
        lda #<reloc_src
        sta src
        lda #>reloc_src
        sta src+1
        lda #<COPY_AT
        sta dst
        lda #>COPY_AT
        sta dst+1
        ldx #>(RELOC_LEN + 255)
        ldy #0
-       lda (src),y
        sta (dst),y
        iny
        bne -
        inc src+1
        inc dst+1
        dex
        bne -
        lda #$7f        ; no CIA interrupts
        sta $dc0d
        sta $dd0d
        lda $dc0d
        lda $dd0d
        lda #$0b        ; screen off while building
        sta $d011
        jsr build_charsets
        jsr copy_screen
        jsr setup_sprites

        lda #$00
        sta $d020
        sta $d021
        lda #$18        ; multicolour text, 40 columns
        sta $d016
        jsr top_regs
        lda #$1b
        sta $d011
        lda #SPLIT
        sta $d012
        lda #<irq
        sta $0314
        lda #>irq
        sta $0315
        lda #$01
        sta $d01a
        sta $d019
        jsr ui_init
        cli
main    lda frame
        bne +
        inc samples             ; bus samples since the last frame (max 255)
        bne ++
        dec samples
++      lda $dd00               ; drives at work: a line held low
        and #$c0
        cmp #$c0
        beq main
        lda #1
        sta busy
        bne main
+
        lda #0
        sta frame
        jsr ui_frame
        jmp main

; ---------------------------------------------------------------------------
; Raster IRQ: the header band (top of the frame up to SPLIT) and the body
; band use their own character sets and shared multicolours. The switch
; happens inside row 6, which is blank in both sets.
irq     lda $d012
        cmp #SPLIT-2
        bcc .top
        lda #D018_BODY
        sta $d018
        lda #$0c        ; grey: grid lines, shutters
        sta $d022
        lda #$06        ; blue: disk bodies
        sta $d023
        lda #10         ; next: top of the next frame
        sta $d012
        bne .done
.top    jsr top_regs
        lda #SPLIT
        sta $d012
        inc frame       ; once per frame, in the top border
.done   lda #$01
        sta $d019
        jmp $ea81

top_regs
        lda #D018_HEAD
        sta $d018
        lda #$0b        ; dark grey
        sta $d022
        lda #$0c        ; grey
        sta $d023
        rts

; ---------------------------------------------------------------------------
; Copy the mixed-case character ROM ($D800) to both sets, then put the
; custom glyphs on top.
build_charsets
        lda #$33        ; character ROM visible at $D000
        sta $01
        ldy #0
-       !for p, 0, 7 {
        lda $d800 + p * 256,y
        sta CS_BODY + p * 256,y
        sta CS_HEAD + p * 256,y
        }
        iny
        bne -
        lda #$37
        sta $01

        lda #<header_data
        sta src
        lda #>header_data
        sta src+1
        ldx #0
-       lda header_codes,x
        ldy #>CS_HEAD
        jsr glyph
        inx
        cpx #HEADER_GLYPHS
        bne -

        lda #<body_data
        sta src
        lda #>body_data
        sta src+1
        ldx #0
-       lda body_codes,x
        ldy #>CS_BODY
        jsr glyph
        inx
        cpx #BODY_GLYPHS
        bne -
        rts

; Copy 8 bytes from (src) to glyph A of the set at page Y; src += 8.
glyph   sty dst+1
        ldy #0
        sty cnt
        asl
        rol cnt
        asl
        rol cnt
        asl
        rol cnt
        sta dst
        lda cnt
        clc
        adc dst+1
        sta dst+1
        ldy #7
-       lda (src),y
        sta (dst),y
        dey
        bpl -
        lda src
        clc
        adc #8
        sta src
        bcc +
        inc src+1
+       rts

copy_screen
        ldx #0
-       lda gfx_screen,x
        sta SCREEN,x
        lda gfx_screen+250,x
        sta SCREEN+250,x
        lda gfx_screen+500,x
        sta SCREEN+500,x
        lda gfx_screen+750,x
        sta SCREEN+750,x
        lda gfx_color,x
        sta $d800,x
        lda gfx_color+250,x
        sta $d800+250,x
        lda gfx_color+500,x
        sta $d800+500,x
        lda gfx_color+750,x
        sta $d800+750,x
        inx
        cpx #250
        bne -
        rts

; Sprites 0/1: pointer (hires), 2-5: bulbs (multicolour).
setup_sprites
        ldx #0
-       lda sprite_data,x
        sta SPRITES,x
        lda sprite_data+$40,x
        sta SPRITES+$40,x
        lda sprite_data+$80,x
        sta SPRITES+$80,x
        inx
        cpx #$40
        bne -
        ldx #0
-       lda sprite_block,x
        clc
        adc #SPRITES/64
        sta SCREEN+$3f8,x
        txa
        asl
        tay
        lda sprite_x,x
        sta $d000,y
        lda sprite_y,x
        sta $d001,y
        lda sprite_col,x
        sta $d027,x
        inx
        cpx #SPRITE_COUNT
        bne -
        lda #SPRITE_MSB
        sta $d010
        lda #$3c        ; bulbs multicolour
        sta $d01c
        lda #$01        ; bulb highlight
        sta $d025
        lda #$0c        ; bulb socket
        sta $d026
        lda #$3f
        sta $d015
        rts

frame   !byte 0

!source "ui.asm"
!source "gfx.inc"

!if * > SPRITES { !error "program reaches the sprite area at $2000" }

; The copy engine and the drive images run at $4000; start moves them there.
reloc_src
!pseudopc COPY_AT {
!source "copy.asm"
}
RELOC_LEN = * - reloc_src
