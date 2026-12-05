; badline terminal – a small PETSCII terminal with phone book for a SwiftLink
; (6551 ACIA at $DE00, NMI) and a Hayes modem. Own code (MIT/Apache-2.0).
;
; Build: acme -f cbm -o terminal.prg terminal.asm
;
; Layout: BASIC stub, $0810 JMP start, $0813 address of the phone book. The
; phone book is the last thing in the file, so badline replaces it by cutting
; the PRG there and appending its own: count byte, then per entry the name
; and "host:port" as zero-terminated ASCII strings (at most 20 entries).
;
; Receive: the NMI handler puts bytes into a 256-byte ring at $C000 and drops
; RTS when it is nearly full (the modem holds its data); the main loop prints
; them through CHROUT (the KERNAL screen editor does the PETSCII controls) and
; raises RTS again. The main loop never reads the ACIA status (that would clear
; the interrupt flag under the NMI handler's feet); it sends with a delay of
; more than one character time instead.

!cpu 6502

CHROUT  = $ffd2
GETIN   = $ffe4
PLOT    = $fff0

ACIA    = $de00         ; data, status, command, control
CMD_ON  = $09           ; DTR on, receiver interrupt on, RTS on
CMD_RTS = $01           ; same with RTS off (flow control: hold the data)
CMD_OFF = $02           ; DTR off: the modem hangs up

buf     = $c000
ptr     = $fb           ; phone book pointer
sptr    = $22           ; string pointer for prs
head    = $fd           ; ring buffer write index (NMI)
tail    = $fe           ; ring buffer read index

QUOTE   = $d4           ; screen editor quote mode
INSERT  = $d8           ; pending inserts
BLNSW   = $cc           ; cursor blink off when non-zero
BLNON   = $cf           ; cursor currently shown
GDBLN   = $ce           ; character under the cursor
PNT     = $d1
PNTR    = $d3
USER    = $f3
GDCOL   = $0287

MAXENT  = 20

* = $0801
        !word stub_end, 10
        !byte $9e
        !text "2064", 0
stub_end
        !word 0

* = $0810
        jmp start
        !word book

; ------------------------------------------------------------------ start

start   sei
        lda #<nmi
        sta $0318
        lda #>nmi
        sta $0319
        lda #0
        sta head
        sta tail
        sta sel
        sta ACIA+1              ; programmed reset
        lda #$1f                ; 19200 × 2 = 38400 baud, 8N1, internal clock
        sta ACIA+3
        lda #CMD_ON
        sta ACIA+2
        cli
        lda #$80                ; all keys repeat
        sta $028a

; ------------------------------------------------------------------ phone book

bookscr lda #0
        sta $d020
        sta $d021
        lda #1
        sta BLNSW
        lda #$0e                ; lower/upper case
        jsr CHROUT
        lda #$08                ; no C=+SHIFT switching
        jsr CHROUT
        lda book
        cmp #MAXENT+1
        bcc +
        lda #MAXENT
+       sta count
        lda sel
        cmp count
        bcc +
        lda #0
        sta sel
+       lda #$93
        jsr CHROUT
        ldx #<title
        ldy #>title
        jsr prs
        clc
        ldx #23
        ldy #1
        jsr PLOT
        ldx #<help
        ldy #>help
        jsr prs
redraw  jsr drawlist

bookkey jsr drain
        jsr GETIN
        beq bookkey
        cmp #$11                ; cursor down
        bne +
        ldx sel
        inx
        cpx count
        bcs bookkey
        stx sel
        jmp redraw
+       cmp #$91                ; cursor up
        bne +
        lda sel
        beq bookkey
        dec sel
        jmp redraw
+       cmp #$0d
        beq dialsel
        cmp #$54                ; T
        bne +
        jmp terminal
+       cmp #$31                ; 1-9: dial that entry
        bcc bookkey
        cmp #$3a
        bcs bookkey
        sbc #$30                ; carry clear: subtracts $31
        cmp count
        bcs bookkey
        sta sel
        jsr drawlist
        ; fall through

dialsel lda count
        beq bookkey
        lda #$93
        jsr CHROUT
        ldx #<dialing
        ldy #>dialing
        jsr prs
        lda sel
        jsr findent
        ldx #30
        jsr prtrim
        lda #$0d
        jsr CHROUT
        jsr skipstr             ; ptr → host
        lda #$9b
        jsr CHROUT
        ldx #0
-       lda atdt,x
        beq +
        jsr send
        inx
        bne -
+       ldy #0
-       lda (ptr),y
        beq +
        cmp #$61                ; upper case: the echo then reads as lower case
        bcc ++
        cmp #$7b
        bcs ++
        and #$df
++      jsr send
        iny
        bne -
+       lda #$0d
        jsr send
        jmp termloop

; List rows 2.., the selected entry reversed; host of the selection in row 24.
drawlist
        lda #0
        sta idx
-       lda idx
        cmp count
        bcs dlhost
        clc
        adc #2
        tax
        ldy #0
        clc
        jsr PLOT
        ldx idx
        lda #$9a                ; light blue
        cpx sel
        bne +
        lda #$05                ; white, reversed
        jsr CHROUT
        lda #$12
+       jsr CHROUT
        lda #$20
        jsr CHROUT
        lda idx
        clc
        adc #1
        jsr prnum
        lda #$20
        jsr CHROUT
        lda idx
        jsr findent
        ldx #35
        jsr prfield
        lda #$92
        jsr CHROUT
        inc idx
        jmp -
dlhost  lda count
        beq +
        clc
        ldx #24
        ldy #1
        jsr PLOT
        lda #$9f                ; cyan
        jsr CHROUT
        lda sel
        jsr findent
        jsr skipstr
        ldx #37                 ; up to column 37: no scrolling in the last row
        jsr prfield
+       rts

; ------------------------------------------------------------------ terminal

terminal
        lda #$93
        jsr CHROUT
        ldx #<termhelp
        ldy #>termhelp
        jsr prs
termloop
        lda #0
        sta BLNSW               ; cursor on
tl      jsr getrx
        bcs tkey
        pha
        jsr curoff
        pla
        jsr CHROUT
        lda #0
        sta QUOTE
        sta INSERT
tkey    jsr GETIN
        beq tidle
        cmp #$85                ; F1: hang up
        beq hangup
        jsr send
tidle   lda head
        cmp tail
        bne tl
        lda #0
        sta BLNSW
        jmp tl

hangup  jsr curoff
        lda #CMD_OFF
        sta ACIA+2
        ldx #40                 ; ~50 ms
        ldy #0
-       dey
        bne -
        dex
        bne -
        lda #CMD_ON
        sta ACIA+2
        lda head
        sta tail
        jmp bookscr

; Hide the cursor before printing (the KERNAL only does that for its own output).
curoff  sei
        lda #1
        sta BLNSW
        lda BLNON
        beq +
        lda #0
        sta BLNON
        ldy PNTR
        lda GDBLN
        sta (PNT),y
        lda GDCOL
        sta (USER),y
+       cli
        rts

; ------------------------------------------------------------------ serial

nmi     pha
        txa
        pha
        lda ACIA+1              ; clears the interrupt
        and #$08                ; receiver full?
        beq +
        lda ACIA
        ldx head
        sta buf,x
        inx
        stx head
        txa
        sec
        sbc tail
        cmp #200
        bcc +
        lda #CMD_RTS
        sta ACIA+2
+       pla
        tax
        pla
        rti

; Next received byte in A (carry clear), carry set when there is none.
getrx   ldx tail
        cpx head
        beq ++
        lda buf,x
        inx
        stx tail
        pha
        lda ACIA+2
        and #$0c
        bne +
        lda head
        sec
        sbc tail
        cmp #64
        bcs +
        lda #CMD_ON
        sta ACIA+2
+       pla
        clc
        rts
++      sec
        rts

drain   jsr getrx
        bcc drain
        rts

; Send A; X and Y are kept. Waits longer than one character at 38400 baud.
send    sta ACIA
        txa
        pha
        ldx #80
-       dex
        bne -
        pla
        tax
        rts

; ------------------------------------------------------------------ phone book data

; ptr → name of entry A.
findent sta tmp
        lda #<(book+1)
        sta ptr
        lda #>(book+1)
        sta ptr+1
-       lda tmp
        beq +
        jsr skipstr
        jsr skipstr
        dec tmp
        jmp -
+       rts

; ptr → after the zero-terminated string at ptr.
skipstr ldy #0
-       lda (ptr),y
        inc ptr
        bne +
        inc ptr+1
+       cmp #0
        bne -
        rts

; Print the ASCII string at ptr in X columns (cut or padded with spaces).
prfield ldy #0
-       lda (ptr),y
        beq pad
        jsr a2p
        jsr CHROUT
        iny
        dex
        bne -
        rts
pad     lda #$20
        jsr CHROUT
        dex
        bne pad
        rts

; Same without padding.
prtrim  ldy #0
-       lda (ptr),y
        beq +
        jsr a2p
        jsr CHROUT
        iny
        dex
        bne -
+       rts

; ASCII → PETSCII for the lower/upper case character set.
a2p     cmp #$41
        bcc ++
        cmp #$5b
        bcs +
        ora #$80                ; A-Z
        rts
+       cmp #$61
        bcc ++
        cmp #$7b
        bcs +
        and #$df                ; a-z
        rts
+       lda #$2d                ; { | } ~
++      rts

; Print A (1-20) right-aligned in two columns.
prnum   ldx #$20
        cmp #10
        bcc +
        ldx #$31
        sbc #10
        cmp #10
        bcc +
        ldx #$32
        sbc #10
+       pha
        txa
        jsr CHROUT
        pla
        ora #$30
        jmp CHROUT

; Print the zero-terminated PETSCII string at X/Y.
prs     stx sptr
        sty sptr+1
        ldy #0
-       lda (sptr),y
        beq +
        jsr CHROUT
        iny
        bne -
+       rts

; ------------------------------------------------------------------ texts

title   !byte $05, $12
        !pet " badline terminal       SwiftLink $DE00"
        !byte $92, $0d, 0
help    !byte $9b
        !pet "RETURN/1-9 dial  T terminal  F1 hang up"
        !byte 0
dialing !byte $9b
        !pet "Dialing "
        !byte $05, 0
termhelp
        !byte $9b
        !pet "AT commands, e.g. ATDT host:port"
        !byte $0d
        !pet "F1 = hang up and back to the phone book"
        !byte $0d, $0d, 0
atdt    !raw "ATDT", 0

sel     !byte 0
count   !byte 0
idx     !byte 0
tmp     !byte 0

; ------------------------------------------------------------------ phone book
; Default entries; badline replaces everything from here with the user's.

book    !byte 14
        !raw "Particles! BBS", 0, "particlesbbs.dyndns.org:6400", 0
        !raw "The Hidden", 0, "the-hidden.hopto.org:64128", 0
        !raw "Rapid Fire BBS", 0, "rapidfire.hopto.org:64128", 0
        !raw "Borderline BBS", 0, "borderlinebbs.dyndns.org:6400", 0
        !raw "C64 Ultimate Club", 0, "c64u.club:6400", 0
        !raw "Word BBS", 0, "wordbbs.hopto.org:64128", 0
        !raw "Cottonwood BBS (Color 64)", 0, "cottonwoodbbs.dyndns.org:6502", 0
        !raw "Citadel 64 (Color 64)", 0, "citadel64.thejlab.com:6400", 0
        !raw "Syd Bolton's PHII (1980s)", 0, "bbs.sydbolton.ca:6502", 0
        !raw "NeuraWeb", 0, "petscii.neuraweb.io:6400", 0
        !raw "Tacopronto (Synchronet)", 0, "tacopronto.bbs.io:2064", 0
        !raw "CIB (Image BBS 64)", 0, "cib.dyndns.org:6404", 0
        !raw "P2I Lab (EN/FR)", 0, "bbs.p2i-lab.com:6400", 0
        !raw "Retro Campus", 0, "bbs.retrocampus.com:23", 0
