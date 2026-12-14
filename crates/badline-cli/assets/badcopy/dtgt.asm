; BAD-COPY target drive (own code, MIT/Apache-2.0).
; Formats the track in one go (headers with the source ID, empty data
; blocks), starting with the sector that passes a few slots after the one
; under the source head, measures what is left of the old track behind the
; last sector, then takes the source's blocks one at a time and writes each
; behind its header. Behind the last sector the old remnant is overwritten
; with gap bytes (fill), so no old header survives.
; Build: acme -f plain -o dtgt.bin dtgt.asm

ROLE = 2
!source "dcommon.asm"

HT      = $0100         ; first header group per sector, 5 bytes each, then
IDG     = HT + 105      ; the second group (ID, $0f, $0f); sent by the source
BUF     = $06bb         ; one GCR block, 325 bytes, up to $07ff

PHASE   = 8             ; our sector s passes this many slots after the
                        ; source's sector s

first   = $8d           ; first sector of the format
lastsec = $8e           ; last sector of the format (the fill goes behind it)
fill    = $90           ; 2 bytes: fill length, 0 = done
endf    = $92           ; source has no more blocks
held    = $96           ; sector in the buffer, $ff = none
werr    = $97           ; write errors for the report (no verify yet: 0)
seen    = $98           ; headers seen after the end packet

!zone work
work    lda cmd
        cmp #OP_INIT
        bne +
        jsr home
        lda #1
        sta rep
        lda DSK
        and #$10
        bne ++
        inc rep                 ; 2 = write protected
++      rts
+       cmp #OP_COPY
        bne ++
        lda cmd+3
        jsr seek
        jmp target
++      rts

; ------------------------------------------------------------------- GCR ---
; d0..d3 -> g0..g4, bit by bit (only used before the format)
; 5-bit code -> low nibble (sector number in a header); invalid = $ff
dlo     !byte $ff, $ff, $ff, $ff, $ff, $ff, $ff, $ff
        !byte $ff, $08, $00, $01, $ff, $0c, $04, $05
        !byte $ff, $ff, $02, $03, $ff, $0f, $06, $07
        !byte $ff, $09, $0a, $0b, $ff, $0d, $0e, $ff

; header group after a sync, checked against our header table: secn, C set
; when it is none of ours (fast: the data sync must still be ahead)
!zone thdr
thdr    lda DDAT
        clv
        ldy #0
-       bvc -
        clv
        lda DDAT
        sta g0,y
        iny
        cpy #5
        bne -
        ; the held sector? Compared while the ID group passes, so that
        ; wblock still counts the bytes up to its data block exactly
        ; (empty data blocks share bytes 2-3 with some headers: all 5)
        lda held
        bmi .dec
        asl
        asl
        adc held                ; (C clear: held < 64)
        tax
        ldy #0
-       bvc -
        clv
        lda g0,y
        cmp HT,x
        bne .dec
        inx
        iny
        cpy #5
        bne -
        jmp wblock
.dec    ; sector = high nibble (code $0a = 0, $0b = 1) * 16 + low nibble
        lda g3
        asl
        lda g2
        and #$0f
        rol
        eor #$0a
        cmp #2
        bcs .bad
        asl
        asl
        asl
        asl
        sta t
        lda g3
        lsr
        lsr
        and #$1f
        tax
        lda dlo,x
        ora t
        sta secn
        cmp nsec
        bcs .bad
        asl
        asl
        adc secn
        tax
        ldy #0
-       lda g0,y
        cmp HT,x
        bne .bad
        inx
        iny
        cpy #5
        bne -
        clc
        rts
.bad    sec
        rts

; ---------------------------------------------------------------- bursts ---
; Receiver side of one chunk: waits in a 7-cycle loop for the start edge
; (D = start + 1..7), reads at R0 = D + 19 = W0 + 2..8 and then every
; 14/10/10/25 cycles. Base and count are patched into rs/rc.
!zone rchunk
rchunk  ldy #0
        ldx pre
.wait   cpx IEC
        beq .wait
!if >* != >.wait { !error "burst start loop crosses a page" }
        nop
        nop
        nop
        nop
        nop
        bit $00
!zone rl
rl      lda IEC                 ; R0
        asl
        nop
        nop
        nop
        nop
        eor IEC                 ; R1
        asl
        asl
        asl
        eor IEC                 ; R2
        asl
        nop
        nop
        eor IEC                 ; R3
rk      eor #$00
!zone rs
rs      sta $ffff,y
        nop
        nop
        bit $00
        iny
rc      cpy #$00
        bne rl
!if >* != >rl { !error "burst receive loop crosses a page" }
        rts

; take one packet: header into pk, for data kinds 325 bytes into BUF
!zone raccept
raccept lda #$00                ; release DATA: go ahead
        sta IEC
        lda #pk
        sta rs+1
        lda #0
        sta rs+2
        lda #4
        sta rc+1
        jsr rchunk
        lda #CHUNK
        sta rc+1
        ldx #5
        ldy #>BUF
        lda #<BUF
        bit pk
        bpl +
        ldx #PK_END             ; (never the V flag: byte ready sets it)
        cpx pk
        beq .done               ; END: no data
        ldx #55
        stx rc+1
        ldx #2
        ldy #>HT
        lda #<HT
+       sta rs+1
        sty rs+2
-       stx ci
        jsr rchunk
        lda rs+1
        clc
        adc rc+1
        sta rs+1
        bcc +
        inc rs+2
+       ldx ci
        dex
        bne -
.done   lda #$02
        sta IEC
        rts

; ------------------------------------------------------------ disk writes ---
; A = byte waiting in the port, then write mode on
!zone wmode
wmode   sta DDAT
        lda #PCR_WRITE
        sta DPCR
        lda #$ff                ; (returns A = $ff)
        sta DDDR
        clv
        rts

; let the last byte leave the shift register, back to reading
!zone rmode
rmode   bvc rmode
        clv
        lda #PCR_READ
        sta DPCR
        lda #$00
        sta DDDR
        rts

; Y times A
!zone wrep
wrep    bvc wrep
        clv
        sta DDAT
        dey
        bne wrep
        rts

; 5 bytes from HT,x (x = sector * 5), then the ID group
!zone whdr
whdr    ldy #5
-       lda HT,x
--      bvc --
        clv
        sta DDAT
        inx
        dey
        bne -
        ldx #0
-       lda IDG,x
--      bvc --
        clv
        sta DDAT
        inx
        cpx #5
        bne -
        rts

; the 325 bytes of BUF
!zone wbuf
wbuf    ldy #0
-       lda BUF,y
--      bvc --
        clv
        sta DDAT
        iny
        bne -
-       lda BUF+256,y
--      bvc --
        clv
        sta DDAT
        iny
        cpy #325-256
        bne -
        rts

; fill bytes behind the last sector's tail gap
!zone wfill
wfill   ldx fill
        ldy fill+1
        iny
        txa                     ; low byte 0: one round less
        beq +
-       lda #$55
--      bvc --
        clv
        sta DDAT
        dex
        bne -
+       dey
        bne -
        lda #0
        sta fill
        sta fill+1
        rts

; ------------------------------------------------------------------ copy ---
!zone target
target  lda #$ff
        sta held
        lda #0
        sta endf
        sta werr
        sta seen
        sta secn
        ; empty data block into the buffer: 55 d4 a5 29 4a, then
        ; 64 x 52 94 a5 29 4a
        ldx #0
        ldy #0
-       lda empty,x
        sta BUF,y
        sta BUF+65,y
        sta BUF+130,y
        sta BUF+195,y
        sta BUF+260,y
        inx
        cpx #5
        bne +
        ldx #0
+       iny
        cpy #65
        bne -
        lda #$55
        sta BUF
        lda #$d4
        sta BUF+1
        ; INFO from the source: which sector it sees now
-       lda IEC
        and #$04
        beq -
        jsr raccept
        lda pk+1
        bmi +
        sec
        sbc #PHASE
        bcs ++
        adc nsec                ; (wraps past $ff: carry set)
        bcs ++
+       lda #0
++      sta first
        jsr format
        jsr measure
        ; main loop: take a block while the buffer is free, write it behind
        ; its header; behind the last sector write the fill once
.loop   lda endf              ; (END comes only while no block is held)
        beq .poll
        lda fill
        ora fill+1
        bne .poll
        jmp .done
.poll   bit DSK
        bpl .sync
        lda endf
        bne .poll
        lda held
        cmp #$ff
        bne .poll
        lda IEC
        and #$04
        beq .poll
        jsr raccept
        lda pk
        bpl +
        cmp #PK_END
        bne .loop
        sta endf
        jmp .loop
+       sta held
        jmp .loop
.sync   jsr thdr
        bcs .loop
        lda endf
        beq +
        inc seen                ; the last sector's header never comes:
        lda seen                ; no fill then
        cmp #100
        bcc +
        lda #0
        sta fill
        sta fill+1
        jmp .loop
+       lda secn
        cmp lastsec
        bne .loop
        lda fill
        ora fill+1
        beq .loop
        jsr dofill
        jmp .loop
.done   lda #1
        sta rep
        lda werr
        sta rep+1
        rts

empty   !byte $52, $94, $a5, $29, $4a

; Whole track in one go from sector 'first': sync, header, 9 gap bytes,
; sync, empty data block, tail gap.
!zone format
format  lda first
        sta secn
        clc
        adc nsec
        sbc #0                  ; first + nsec - 1 (carry clear: -1 more)
        cmp nsec
        bcc +
        sbc nsec
+       sta lastsec
        lda #$55
        jsr wmode
        lda #$55                ; a lead-in: the splice with the old track can
        ldy #6                  ; look like a short sync, and a header read
        jsr wrep                ; there must end before the first real sync
        lda nsec
        sta cnt
.sec    lda #$ff
        ldy #5
        jsr wrep
        lda secn
        asl
        asl
        adc secn
        tax
        jsr whdr
        lda #$55
        ldy #9
        jsr wrep
        lda #$ff
        ldy #5
        jsr wrep
        jsr wbuf
        lda #$55
        ldy tail
        jsr wrep
        inc secn
        lda secn
        cmp nsec
        bcc +
        lda #0
        sta secn
+       dec cnt
        bne .sec
        jmp rmode

; After the format: time from the end of the write to the sync of the first
; header = what is left of the old track; fill = its length in bytes minus
; a margin (the sync is seen ~1.25 bytes after it begins).
!zone measure
measure lda #$ff
        sta T2L
        sta T2H
        lda #0
        sta fill
        sta fill+1
        lda #20
        sta fails
.next   jsr wsync
        bcs .miss
-       lda T2H
        ldx T2L
        cmp T2H
        bne -
        sta cnth
        stx cnt
        jsr thdr
        bcs .next
        lda secn
        cmp first
        bne .next
        ; elapsed = $ffff - T2 in byte times: bt steps until T2 passes $ffff
-       lda cnt
        clc
        adc bt
        sta cnt
        bcc +
        inc cnth
        beq ++
+       inc fill
        bne -
        inc fill+1
        bne -
++      lda fill
        sec
        sbc #6
        sta fill
        lda fill+1
        sbc #0
        sta fill+1
        bcs +
        lda #0
        sta fill
        sta fill+1
+       rts
.miss   dec fails
        bne .next
        rts

; header of the held sector just read (thdr counted its ID group): let 7
; gap bytes pass, then write sync + block from there like the DOS does
; (switching to write mode inside the old sync would split it with junk
; bits), + tail and fill behind the last sector
!zone wblock
wblock  ldy #7
-       bvc -
        clv
        dey
        bne -
        lda held
        sta secn
        lda #$ff
        sta held
        jsr wmode
        ldy #4
        jsr wrep
        jsr wbuf
        jmp tailfill

; header of the last sector, block not held: skip the block, then write
; tail and fill
!zone dofill
dofill  jsr wsync
        bcs .x
        ldx #325-256
        ldy #2
-       bvc -
        clv
        dex
        bne -
        dey
        bne -
        lda #$55
        jsr wmode

tailfill
        lda secn
        cmp lastsec
        bne +
        lda fill
        ora fill+1
        beq +
        lda #$55
        ldy tail
        jsr wrep
        jsr wfill
+       lda #$55
        ldy #1
        jsr wrep
        jmp rmode
.x      rts

!if * > BUF { !error "target image reaches the buffer" }
