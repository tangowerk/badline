; badline snapshot program (#58), restore part. Runs from whole free pages of
; the snapshot (any page-aligned BASE); assembled twice, the differing bytes are
; the high bytes badline-cli/src/snapcart.rs relocates:
;   acme -f plain -DBASE=0x1000 -o snapprg-1000.bin snapprg.asm
;   acme -f plain -DBASE=0x2000 -o snapprg-2000.bin snapprg.asm
; snapcart.rs fills in the data block, the stream start (rd's operand) and
; appends the CIA writes at `seq`.
;
; No zero page: it is part of the image being written. The stack is two bytes
; below the restart stub, left out of the image (unused stack, below S).
;
; Stream: $00-$7F literal run of n+1 bytes; $80-$BF match of (n&$3F)+2 bytes,
; distance = next byte + 1; $C0-$FE match of (n&$3F)+3 bytes, 16-bit distance;
; $FF lo hi port: continue writing at hi:lo with $01 = port while writing.
; The stream ends where p_end says (an end marker could be overwritten by the
; last bytes written). Matches never reach back past their segment.

!ifndef BASE { BASE = $1000 }

        * = BASE
        jmp start
p_s     !byte 0         ; +3 stack pointer for the stub's RTI
p_stub  !word 0         ; +4 stub address (on the stack page)
p_end   !word 0         ; +6 stream end (last byte + 1)
p_sdec  !byte 0         ; +8 stack pointer while unpacking
vic     !fill 47, 0     ; +9 $D000-$D02E
sid     !fill 25, 0     ; +56 $D400-$D418
port    !byte $34       ; +81
tmp     !word 0         ; +82

get                     ; +84
rd      lda $ffff       ; +85: the stream start
        inc rd+1
        bne +
        inc rd+2
+       rts
!if rd != BASE + 84 { !error "rd moved: update snapcart.rs" }

put     ldy port        ; keeps A
        sty $01
wr      sta $ffff
        ldy #$34
        sty $01
        inc wr+1
        bne +
        inc wr+2
+       rts

start   ldx p_sdec
        txs
token   lda rd+1
        cmp p_end
        bne +
        lda rd+2
        cmp p_end+1
        bne +
        jmp done
+       jsr get
        cmp #$80
        bcs match
        tax
        inx
-       jsr get
        jsr put
        dex
        bne -
        beq token

match   cmp #$ff
        beq seg
        cmp #$c0
        bcs long
        and #$3f
        adc #2          ; C clear
        tax
        jsr get
        sta tmp
        lda wr+1
        clc
        sbc tmp         ; - (byte + 1)
        sta mr+1
        lda wr+2
        sbc #0
        sta mr+2
        jmp copy
long    and #$3f
        adc #2          ; C set: + 3
        tax
        jsr get
        sta tmp
        jsr get
        sta tmp+1
        lda wr+1
        sec
        sbc tmp
        sta mr+1
        lda wr+2
        sbc tmp+1
        sta mr+2
copy    ldy port
        sty $01
mr      lda $ffff
        ldy #$34
        sty $01
        inc mr+1
        bne +
        inc mr+2
+       jsr put
        dex
        bne copy
        jmp token

seg     jsr get
        sta wr+1
        jsr get
        sta wr+2
        jsr get
        sta port
        jmp token

; --- the chips (I/O on, everything else RAM) ---------------------------------
done    lda #$35
        sta $01
        ldx #$2e
-       lda vic,x       ; $D01E/$D01F ignore writes, $D019 is acked below
        sta $d000,x
        dex
        bpl -
        lda #$ff
        sta $d019
        ldx #$18
-       lda sid,x
        sta $d400,x
        dex
        bpl -
        ldx #0          ; CIAs: ports, TOD, counters, latches
        jsr writes
        lda $dc0d       ; drop flags raised meanwhile
        lda $dd0d
        jsr writes      ; interrupt masks
        ldx p_s
        txs
        jmp (p_stub)    ; rebuilds these pages, $00/$01, A/X/Y, RTI

writes  lda seq,x       ; lo, hi, value; hi = 0 ends the list
        sta w+1
        lda seq+1,x
        sta w+2
        lda seq+2,x
        inx
        inx
        inx
        ldy w+2
        beq +
w       sta $ffff
        bne writes
+       rts
seq
