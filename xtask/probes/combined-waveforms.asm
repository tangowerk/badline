; Measurement probe for M6b (own code): run with `cargo xtask u64-oracle <prg> --dump 1000:32768 --no-badline`;
; pair each sample with badline's voice-3 accumulator at the same read (temporary trace in
; Sid::read_reg) to get acc>>12 -> OSC3 tables. Build: acme -f cbm -o cw.prg combined-waveforms.asm
; Combined-waveform probe: voice 3 OSC3 sampled 4096x per waveform (14-cycle loop),
; two passes per waveform (second one 7 cycles later). Results at $1000 + 8K*n.

* = $0801
!byte $0b,$08,$0a,$00,$9e,$32,$30,$36,$31,$00,$00,$00
* = $080d
        sei
        lda #$7f
        sta $dc0d
        lda $dc0d
        lda #0
        sta $d011
        sta $d418
        sta $d410          ; pw = 0: pulse always high
        sta $d411
        lda #$24
        sta $d40e
        lda #$01
        sta $d40f          ; freq $0124
        lda #>$1000
        sta dst
        ldx #0
wf:     lda waves,x
        beq done
        sta cur
        stx widx
        lda #0
        sta pass
pass_l: jsr vbl
        lda #$08
        ora cur
        sta $d412          ; test on (with waveform)
        lda dst
        sta st+2
        ldy #16
        ldx #0
        lda pass
        beq +
        nop                ; +7 cycles for pass 1
        nop
        bit $ea
        nop
+       lda cur
        sta $d412          ; test off: oscillator runs
l:      lda $d41b
st:     sta $1000,x
        inx
        bne l
        inc st+2
        dey
        bne l
        lda dst
        clc
        adc #$10
        sta dst
        inc pass
        lda pass
        cmp #2
        bne pass_l
        ldx widx
        inx
        jmp wf
done:   lda #$a5
        sta $02
        jmp *
vbl:    bit $d011
        bpl vbl
-       bit $d011
        bmi -
        rts
waves:  !byte $30,$50,$60,$70,0
cur:    !byte 0
widx:   !byte 0
pass:   !byte 0
dst:    !byte 0
