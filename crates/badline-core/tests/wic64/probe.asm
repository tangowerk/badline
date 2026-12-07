; WiC64 probe for tests/wic64.rs: sends the request at REQ (length in REQLEN),
; receives the answer header (HDRLEN bytes) to $C200 and the data to $C300, then
; writes $A5 to $C0FF ($EE on a timeout). Same handshake order as the WiC64
; library (BSD-2, WiC64-Team): PA2 high + port output, byte → strobe → FLAG2;
; port input, PA2 low, FLAG2, dummy read, then FLAG2 → read per byte.
; Build: acme -f cbm -o probe.prg probe.asm

        * = $C000
REQLEN  = $C0F0         ; request length (set by the test)
HDRLEN  = $C0F1         ; answer header length (2 legacy, 3 standard, 5 extended)
DONE    = $C0FF
REQ     = $C400

        sei
        lda $dd0d               ; clear FLAG2
        lda $dd02
        ora #$04
        sta $dd02               ; PA2 output
        lda $dd00
        ora #$04
        sta $dd00               ; PA2 high: C64 sends
        lda #$ff
        sta $dd03               ; port B output
        ldx #0
send    lda REQ,x
        sta $dd01
        jsr wait
        inx
        cpx REQLEN
        bne send

        lda #$00
        sta $dd03               ; port B input
        lda $dd00
        and #$fb
        sta $dd00               ; PA2 low: ready to receive
        jsr wait                ; direction confirmed
        lda $dd01               ; strobe: module may send

        ldx #0
hdr     jsr wait
        lda $dd01
        sta $c200,x
        inx
        cpx HDRLEN
        bne hdr

        ; size: legacy = hi/lo, others lo/hi (only sizes < 256 here)
        lda HDRLEN
        cmp #2
        bne +
        ldy $c201
        jmp gotsize
+       ldy $c201
gotsize sty $c0fe
        ldx #0
        cpy #0
        beq fin
data    jsr wait
        lda $dd01
        sta $c300,x
        inx
        dey
        bne data

fin     lda #$00
        sta $dd03
        lda $dd0d
        lda #$a5
        sta DONE
        cli
-       jmp -

; wait for FLAG2 (about 2 s), else give up
wait    lda #$00
        sta $fb
        lda #$04
        sta $fc
-       lda #$10
        bit $dd0d
        bne ok
        dec $fd
        bne -
        dec $fb
        bne -
        dec $fc
        bne -
        lda #$ee
        sta DONE
        cli
-       jmp -
ok      rts
