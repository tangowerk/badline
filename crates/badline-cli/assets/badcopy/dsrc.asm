; BAD-COPY source drive (own code, MIT/Apache-2.0).
; Reads the data blocks of a track as raw GCR, checks them (decoded
; checksum) and sends good ones to the target drive; sectors that stay bad
; after the retries are counted and left out.
; Build: acme -f plain -o dsrc.bin dsrc.asm

ROLE = 1
!source "dcommon.asm"

HT      = $0100         ; header GCR for the target (buffer chunks 0-1)

hg      = $80           ; 10 header GCR bytes
tg3     = $8b           ; raw GCR bits of the track number in header byte 3
tg4     = $8c           ; and byte 4
hdrid   = $9a           ; 2 bytes: id2, id1 of the last good header
left    = $9e           ; sectors still to send
bad     = $9f           ; sectors given up
retries = $96

!zone work
work    lda cmd
        cmp #OP_INIT
        bne +
        jsr home
        lda #18
        jsr seek
        jsr findhdr
        bcs ++
        inc rep                 ; 1 = disk readable
        lda hdrid
        sta rep+1
        lda hdrid+1
        sta rep+2
++      rts
+       cmp #OP_COPY
        bne ++
        lda cmd+3
        jsr seek
        lda cmd+4
        sta retries
        jmp source
++      rts

; ------------------------------------------------------------- disk reads ---
; first header group after a sync, checked fast against this track (the
; data sync follows soon): secn; C set when not a header of trk
rdhdr   lda #5
        jsr rdraw
        bcs .x
        lda hg                  ; $08 and the checksum's high bits
        cmp #$52
        bne .bad
        lda hg+4                ; track
        cmp tg4
        bne .bad
        lda hg+3
        tax
        and #$03
        cmp tg3
        bne .bad
        txa                     ; sector: high code $0a/$0b, low code
        asl
        lda hg+2
        and #$0f
        rol
        eor #$0a
        cmp #2
        bcs .x
        asl
        asl
        asl
        asl
        sta t
        txa
        lsr
        lsr
        and #$1f
        tay
        lda dlo,y
        ora t
        sta secn
        cmp nsec
        rts
.bad    sec
.x      rts

; A = count: GCR bytes after the next sync into hg; C set on timeout
!zone rdraw
rdraw   sta cnt
        jsr wsync
        bcs .x
        ldy #0
-       bvc -
        clv
        lda DDAT
        sta hg,y
        iny
        cpy cnt
        bne -
        clc
.x      rts

; INIT: read headers until a valid one shows up, with its ID; C set when none
!zone findhdr
findhdr lda #50
        sta fails
.next   dec fails
        beq .none
        lda #10
        jsr rdraw
        bcs .next
        ldx #4
-       lda hg,x
        sta g0,x
        dex
        bpl -
        jsr dec5
        lda d0
        cmp #$08
        bne .next
        ldx #4
-       lda hg+5,x
        sta g0,x
        dex
        bpl -
        jsr dec5
        lda d0
        sta hdrid
        lda d1
        sta hdrid+1
        clc
        rts
.none   sec
        rts

; data block after the header just read into the buffer; C on timeout
!zone rddata
rddata  jsr wsync
        bcs .x
        ldy #0
-       bvc -                   ; chunks 0-1: $0100-$0181
        clv
        lda DDAT
        sta $0100,y
        iny
        cpy #2 * CHUNK
        bne -
        ldy #0
-       bvc -                   ; chunks 2-4: $0700-$07c2
        clv
        lda DDAT
        sta $0700,y
        iny
        cpy #3 * CHUNK
        bne -
        clc
.x      rts

; decoded checksum of the buffer: the XOR of all 260 bytes (block marker,
; data, checksum, two zero bytes) must be $07. Z set when right.
!zone check
check   lda #0
        sta u
        sta ci
-       ldx ci
        lda cha_lo,x
        sta .ld+1
        lda cha_hi,x
        sta .ld+2
        ldy #0
--      ldx #0
.ld     lda $ffff,y
        sta g0,x
        iny
        inx
        cpx #5
        bne .ld
        sty cnt
        jsr dec5
        lda u
        eor d0
        eor d1
        eor d2
        eor d3
        sta u
        ldy cnt
        cpy #CHUNK
        bne --
        inc ci
        lda ci
        cmp #5
        bne -
        lda u
        cmp #$07
        rts

; g0..g4 -> d0..d3
!zone dec5
dec5    lda g0
        lsr
        lsr
        lsr
        tax
        lda dlo,x
        asl
        asl
        asl
        asl
        sta d0
        lda g0
        and #$07
        sta t
        lda g1
        asl
        rol t
        asl
        rol t
        ldx t
        lda dlo,x
        ora d0
        sta d0
        lda g1
        lsr
        and #$1f
        tax
        lda dlo,x
        asl
        asl
        asl
        asl
        sta d1
        lda g1
        lsr
        lda g2
        ror
        lsr
        lsr
        lsr
        tax
        lda dlo,x
        ora d1
        sta d1
        lda g3
        asl
        lda g2
        and #$0f
        rol
        tax
        lda dlo,x
        asl
        asl
        asl
        asl
        sta d2
        lda g3
        lsr
        lsr
        and #$1f
        tax
        lda dlo,x
        ora d2
        sta d2
        lda g3
        and #$03
        sta t
        lda g4
        asl
        rol t
        asl
        rol t
        asl
        rol t
        ldx t
        lda dlo,x
        asl
        asl
        asl
        asl
        sta d3
        lda g4
        and #$1f
        tax
        lda dlo,x
        ora d3
        sta d3
        rts

; 5-bit code -> nibble; invalid codes give $ff
dlo     !byte $ff, $ff, $ff, $ff, $ff, $ff, $ff, $ff
        !byte $ff, $08, $00, $01, $ff, $0c, $04, $05
        !byte $ff, $ff, $02, $03, $ff, $0f, $06, $07
        !byte $ff, $09, $0a, $0b, $ff, $0d, $0e, $ff

; buffer chunks: none crosses a page (the burst loop needs fixed timing);
; 0-1 and 2-4 follow each other (rddata reads them in two runs)
cha_lo  !byte $00, $41, $00, $41, $82, <HT, <HT+55
cha_hi  !byte $01, $01, $07, $07, $07, >HT, >HT+55
cha_n   !byte CHUNK, CHUNK, CHUNK, CHUNK, CHUNK, 55, 55

; ---------------------------------------------------------------- bursts ---
; One chunk: start edge, then per byte four 2-bit pairs at W0 = start + 18,
; W1 = W0 + 14, W2 = W1 + 10, W3 = W2 + 10, 59 cycles a byte. Pairs: CLK =
; bits 7/6/3/2, DATA = bits 5/4/1/0. Ends in the request state (CLK low).
; Base and count are patched into sl/sc.
!zone schunk
!if <* > $c8 { !fill $100 - <*, $ea }   ; a taken branch across a page costs a cycle
schunk  ldy #0
        lda #$00
        sta IEC                 ; start
!zone sl
sl      lax $ffff,y
        lsr
        lsr
        lsr
        lsr
        and #$0a
        sta IEC                 ; W0: bits 7, 5
        txa
        lsr
        lsr
        lsr
        and #$0a
        sta IEC                 ; W1: bits 6, 4
        txa
        and #$0a
        nop
        sta IEC                 ; W2: bits 3, 1
        txa
        asl
        and #$0a
        sta IEC                 ; W3: bits 2, 0
        iny
sc      cpy #$00
        bne sl
!if >* != >sl { !error "burst send loop crosses a page" }
        nop
        lda #$08
        sta IEC                 ; W3 + 10: request state
        rts

; about 60 cycles: the receiver gets back into its start loop
!zone sdelay
sdelay  ldx #10
-       dex
        bne -
        rts

; A = kind, pk+1.. set: request, wait for the target, send the header and
; for data kinds the 325 bytes of the buffer
!zone spacket
spacket sta pk
        jsr request
        jmp sburst

; request a packet: CLK low, wait until the target released DATA (it is
; free and waits for the burst then)
!zone request
request lda #$08
        sta IEC
-       lda IEC
        lsr
        bcs -
        rts

!zone sburst
sburst  jsr sdelay
        lda #pk
        sta sl+1
        lda #0
        sta sl+2
        lda #4
        sta sc+1
        jsr schunk
        ldx #0                  ; data: chunks 0-4
        ldy #5
        lda pk
        bpl +
        ldx #5                  ; INFO: the header table, chunks 5-6
        ldy #7
        cmp #PK_INFO
        bne .done               ; END: no data
+       sty cnt
-       stx ci
        lda cha_lo,x
        sta sl+1
        lda cha_hi,x
        sta sl+2
        lda cha_n,x
        sta sc+1
        jsr sdelay
        jsr schunk
        ldx ci
        inx
        cpx cnt
        bne -
.done   lda #$02                ; busy again
        sta IEC
        rts

; ------------------------------------------------------------------- GCR ---
; d0..d3 -> g0..g4, bit by bit
!zone enc
enc     ldx #0
-       lda d0,x
        lsr
        lsr
        lsr
        lsr
        jsr enc1
        lda d0,x
        and #$0f
        jsr enc1
        inx
        cpx #4
        bne -
        rts
enc1    tay
        lda etab,y
        asl
        asl
        asl
        ldy #5
-       asl
        rol g4
        rol g3
        rol g2
        rol g1
        rol g0
        dey
        bne -
        rts

etab    !byte $0a, $0b, $12, $13, $0e, $0f, $16, $17
        !byte $09, $19, $1a, $1b, $0d, $1d, $1e, $15

; Header GCR for the target, sent with the INFO packet (2 x 55 bytes): first group [08, checksum, sector, track] per sector at HT + 5 *
; sector, second group [id2, id1, 0f, 0f] at HT + 105.
!zone mkht
mkht    lda #0
        sta secn
-       lda #$08
        sta d0
        lda secn
        sta d2
        lda trk
        sta d3
        lda cmd+5
        eor cmd+6
        eor secn
        eor trk
        sta d1
        jsr enc
        lda secn
        asl
        asl
        adc secn
        tax
        jsr .put
        inc secn
        lda secn
        cmp nsec
        bne -
        lda cmd+5
        sta d0
        lda cmd+6
        sta d1
        lda #$0f
        sta d2
        sta d3
        jsr enc
        ldx #105
        jsr .put
        lda HT+3                ; raw GCR of the track number
        and #$03
        sta tg3
        lda HT+4
        sta tg4
        rts
.put    ldy #0
-       lda g0,y
        sta HT,x
        inx
        iny
        cpy #5
        bne -
        rts

; ------------------------------------------------------------------ copy ---
!zone source
source  lda #0
        sta fails
        sta bad
        ldx #20
-       sta st,x
        dex
        bpl -
        lda nsec
        sta left
        jsr mkht
        ; INFO: request first, then read a header and tell its sector at once
        jsr request
        lda #50
        sta fails
-       jsr rdhdr
        bcc +
        dec fails
        bne -
        sec
+       lda #PK_INFO
        sta pk
        lda secn
        bcc +
        lda left                ; nothing readable: the whole track is bad
        sta bad
        lda #0
        sta left
        lda #$ff
+       sta pk+1
        jsr sburst
        ; the target formats now: the first block is read once it is free
        ; (one read before would miss its header and stall the pipeline);
        ; give it time to take the last INFO byte and pull DATA first
        lda #1
        jsr delay
        jsr request
        lda #0
        sta fails
.loop   lda left
        beq .end
        jsr rdhdr
        bcc +
        inc fails
        lda fails
        cmp #40
        bcc .loop
        lda bad                 ; nothing readable any more: give up the rest
        clc
        adc left
        sta bad
        jmp .end
+       lda #0
        sta fails
        ldx secn
        lda st,x
        bmi .loop               ; sent or given up already
        jsr rddata
        bcs .bad
        jsr check
        bne .bad
        lda secn
        jsr spacket
        ldx secn
        lda #$80
        sta st,x
        dec left
        jmp .loop
.bad    ldx secn
        inc st,x
        lda st,x
        cmp retries
        bcc .loop
        beq .loop
        lda #$80
        sta st,x
        inc bad
        dec left
        jmp .loop
.end    lda #PK_END
        jsr spacket
        lda #1
        sta rep
        lda bad
        sta rep+1
        rts

!if * > $0700 { !error "source image reaches the buffer at $0700" }
