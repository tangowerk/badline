; BAD-COPY drive code, part shared by both roles (own code, MIT/Apache-2.0).
; Included by dsrc.asm (source drive) and dtgt.asm (target drive); each
; image is loaded to $01a0 by the bootstrap (boot.asm).
;
; Bus use: ATN is never touched, so devices with a stock DOS stay asleep.
; CLK and DATA carry
;   - C64 <-> drives: the C64 clocks every bit by toggling CLK, DATA holds the
;     bit (slow, stall proof: bad lines, sprites and IRQs only stretch it);
;   - source -> target: timed 2-bit bursts (both drives run with interrupts
;     off, nothing stalls them). The C64 keeps both lines released meanwhile.
; While a drive works it holds DATA low; the C64 waits until both lines are
; released, then reads the replies: 8 bytes from the source and a release
; edge, 8 bytes from the target and a release edge.
;
; Memory: source: buffer chunks 0-1 at $0100, stack $0182-$0191, image from
; $0192, buffer chunks 2-4 at $0700. Target: header table at $0100, stack
; $016e-$017b, image from $017c, buffer at $06bb. The bootstrap at $0700 is
; overwritten once the buffers fill.

!cpu 6510

IEC     = $1800         ; VIA1 port B: 0 DATA in, 1 DATA out, 2 CLK in, 3 CLK out,
                        ; 4 ATN acknowledge, 5-6 device jumpers, 7 ATN in
T2L     = $1808         ; VIA1 timer 2 (remnant measurement)
T2H     = $1809
DSK     = $1c00         ; VIA2 port B: 0-1 stepper, 2 motor, 3 LED, 4 write
                        ; protect (0 = protected), 5-6 density, 7 SYNC (0 = sync)
DDAT    = $1c01
DDDR    = $1c03
DPCR    = $1c0c

PCR_READ  = $ee
PCR_WRITE = $ce


; commands (byte 0 of the 8-byte command)
OP_INIT = 1             ; home the head; source reads the ID, target checks
                        ; write protection
OP_COPY = 2             ; copy one track: op, source, target, track, retries,
                        ; id2, id1, -
OP_QUIT = 3             ; reset back into the DOS

; burst packet kinds (byte 0 of the 4-byte packet header)
PK_INFO = $80           ; +1 = sector under the source head, $ff = none
PK_END  = $ff           ; no more blocks for this track
; 0..20 = data block of that sector, 325 GCR bytes follow

CHUNK   = 65            ; bytes per burst chunk (5 chunks = one GCR block)

; zero page (the DOS is not used again: the drive is reset at the end)
last    = $30           ; IEC value at the last C64 clock edge
tmpb    = $31
cur     = $33           ; track under the head, 0 = unknown
trk     = $34           ; wanted track
nsec    = $35
pre     = $36           ; IEC read value while a burst is requested
cmd     = $38           ; 8 bytes
rep     = $40           ; 8 bytes: this drive's reply
st      = $48           ; 21 bytes: source sector state (tries, bit 7 = done)
g0      = $70           ; 5 GCR bytes
g1      = $71
g2      = $72
g3      = $73
g4      = $74
d0      = $75           ; 4 decoded bytes
d1      = $76
d2      = $77
d3      = $78
t       = $79
u       = $7a
cnt     = $7c
cnth    = $7d
ci      = $7e           ; chunk index
secn    = $8a
fails   = $93
bt      = $94           ; byte time in cycles
tail    = $95           ; tail gap after a data block
ms      = $9c
pk      = $a0           ; 4 bytes: packet header

!if ROLE = 1 {
STACK   = $91           ; $0182-$0191 (buffer chunks 0-1 below)
        * = $0192
} else {
STACK   = $7b           ; $016e-$017b (header table below)
        * = $017c
}

entry   sei
        cld
        ldx #STACK
        txs
        lda $22                 ; DOS: track under the head, 0 = unknown
        sta cur
        lda #$00
        sta IEC
        ; read value while a burst is requested (CLK low, DATA released)
        lda IEC
        and #$60
        sta t
        ora #$04
        sta pre
!if ROLE = 2 {
        ; constant the receive loop XORs out: the jumper bits c (5-6) of its
        ; four reads end up at c<<5 ^ c<<4 ^ c<<1 ^ c = c<<1 ^ c in 8 bits
        lda t
        asl
        eor t
        sta rk+1
}
        lda IEC
        sta last

; ---------------------------------------------------------------- commands ---
!zone idle
idle    lda #$00
        sta IEC
        sta ci
-       jsr getbyte
        ldy ci
        sta cmd,y
        iny
        sty ci
        cpy #8
        bne -
        lda cmd
        cmp #OP_QUIT
        bne +
        jmp ($fffc)
+       ldx #7
        lda #0
-       sta rep,x
        dex
        bpl -
        lda #$02                ; busy: DATA held low until the work is done
        sta IEC
        jsr work
        lda #$00
        sta IEC
!if ROLE = 1 {
        jsr own
        jsr skip
} else {
        jsr skip
        jsr own
}
        jmp idle

; the other drive's reply: 8 bytes + one release edge
!zone skip
skip    ldx #65
-       jsr edge
        dex
        bne -
        rts

; own reply: 8 bytes + one release edge
!zone own
own     lda #0
        sta ci
-       ldx ci
        lda rep,x
        jsr putbyte
        inc ci
        lda ci
        cmp #8
        bne -
        jsr edge
        lda #$00
        sta IEC
        rts

; wait for the next C64 clock edge; A = IEC value at the edge
!zone edge
edge    lda IEC
        tay
        eor last
        and #$04
        beq edge
        sty last
        tya
        rts

; 8 bits from the C64, LSB first, DATA low = 1
!zone getbyte
getbyte ldx #8
-       jsr edge
        lsr
        ror tmpb
        dex
        bne -
        lda tmpb
        rts

; 8 bits to the C64, LSB first, 1 = DATA low
!zone putbyte
putbyte sta tmpb
        ldx #8
-       jsr edge
        lda #0
        lsr tmpb
        bcc +
        lda #$02
+       sta IEC
        dex
        bne -
        rts

; ------------------------------------------------------------- mechanics ---
; motor and LED on, head on a known track
!zone home
home    lda #PCR_READ           ; read mode, byte ready -> SO
        sta DPCR
        lda #$00
        sta DDDR
        lda DSK
        ora #$0c
        sta DSK
        lda cur
        beq bump
        cmp #43
        bcc +
bump    lda #90
        sta cnt
-       jsr stepout
        dec cnt
        bne -
        lda #1
        sta cur
        lda #20
        jmp delay
+       rts

; A = track: step there, set density and the zone values
!zone seek
seek    sta trk
-       lda trk
        cmp cur
        beq .set
        bcc .out
        jsr stepin
        jsr stepin
        inc cur
        bne -
.out    jsr stepout
        jsr stepout
        dec cur
        bne -
.set    lda #8                  ; settle
        jsr delay
        ldx #3
        lda trk
        cmp #18
        bcc +
        dex
        cmp #25
        bcc +
        dex
        cmp #31
        bcc +
        dex
+       lda DSK
        and #$9f
        ora zone_dens,x
        sta DSK
        lda zone_secs,x
        sta nsec
        lda zone_bt,x
        sta bt
        lda zone_tail,x
        sta tail
        rts

zone_dens !byte $00, $20, $40, $60
zone_secs !byte 17, 18, 19, 21
zone_bt   !byte 32, 30, 28, 26
zone_tail !byte 6, 9, 12, 5

; one half-track step
!zone stepin
stepin  ldx DSK
        inx
        jmp step
stepout ldx DSK
        dex
step    txa
        eor DSK
        and #$03
        eor DSK
        sta DSK
        lda #3
        ; fall through

; A = milliseconds
delay   sta ms
-       ldy #199                ; 199 * 5 + overhead = 1000 cycles
--      dey
        bne --
        dec ms
        bne -
        rts

; wait for a sync (about 25 ms); C set on timeout, else V cleared
!zone wsync
wsync   ldy #10
        ldx #0
-       bit DSK
        bpl +
        dex
        bne -
        dey
        bne -
        sec
        rts
+       lda DDAT
        clv
        clc
        rts
