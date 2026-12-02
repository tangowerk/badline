; badline EasyAPI driver for 2 x Am29F040 (EasyFlash) - clean-room implementation
; of the interface in skoe's "EasyFlash Programmer's Guide", chapter 5 (EasyAPI).
;
; Build (acme):  acme -f plain -o eapi.bin eapi.asm
; The code must stay position independent - it only branches internally and
; addresses fixed locations (the $DExx registers and the EasyFlash RAM at
; $DF80-$DFFF). Check after every change that another page-aligned origin gives
; the same bytes:  acme -f plain -DBASE=0x3000 -o /tmp/x.bin eapi.asm && cmp eapi.bin /tmp/x.bin
;
; EAPIInit finds its load page with a JSR to an RTS placed in EasyFlash RAM, checks
; both chips with the autoselect command, copies the resident part (the code that
; runs while the cartridge is in Ultimax mode, where the C64 RAM above $1000 is not
; visible) to RES and builds the jump table at $DF80.

!ifndef BASE { BASE = $c800 }
* = BASE

EF_BANK     = $de00
EF_CTRL     = $de02
CTRL_16K    = $07           ; 16K mode, LED off
CTRL_ULTI   = $85           ; Ultimax, LED on (programming)
CTRL_ULTI_Q = $05           ; Ultimax, LED off (chip detection)

ZP          = $4b           ; EAPIInit only; saved and restored

; EasyFlash RAM layout (all EAPI state lives here)
JT          = $df80         ; 10 x JMP
V_BANK      = $df9e         ; bank mirror (EAPISetBank)
V_PTRLO     = $df9f
V_PTRHI     = $dfa0
V_MODE      = $dfa1         ; $D0 lhlh, $B0 llll, $D4 hhhh
V_LEN0      = $dfa2
V_LEN1      = $dfa3
V_LEN2      = $dfa4
V_VAL       = $dfa5         ; byte written in the final command cycle
V_EXP       = $dfa6         ; expected read-back when the algorithm has ended
V_RET       = $dfa7         ; returned in A (sets Z/N)
V_X         = $dfa8
V_Y         = $dfa9
V_ERR       = $dfaa         ; bit 0 -> C on return
V_TLO       = $dfab         ; target address as passed ($8000-$BFFF or $E000-$FFFF)
V_THI       = $dfac
V_CMD       = $dfad         ; $A0 program, $80 erase
V_KIND      = $dfae         ; 1 = advance the pointer on the way out
V_OPBANK    = $dfaf         ; bank used for the flash command
RES         = $dfb0         ; resident code
V_BASE      = $dffd         ; load page of this driver

; ---------------------------------------------------------------------------
base:
    !byte $65, $61, $70, $69            ; "EAPI" signature
    !pet "eapi-badline-01", 0           ; 16 bytes, 0-terminated PETSCII

; +$14: EAPIInit
init:
    php
    sei
    lda ZP
    pha
    lda ZP+1
    pha
    lda #$60                            ; RTS into EasyFlash RAM
    sta $dfff
    cmp $dfff
    beq +
    lda #1                              ; EAPI_ERR_RAM
    bne err_chain
+   jsr $dfff                           ; leaves its return address on the stack
    tsx
    lda $0100,x                         ; high byte = our page (this JSR is in page 0)
    sta V_BASE
    ; chip detection routine -> $DF80 (ROML first)
    clc
    lda #<(detect_src - base)
    sta ZP
    lda #>(detect_src - base)
    adc V_BASE
    sta ZP+1
    ldy #DETECT_LEN - 1
-   lda (ZP),y
    sta JT,y
    dey
    bpl -
    jsr JT
    cpy #$01
    bne +
    cmp #$a4
    beq ++
+   lda #2                              ; EAPI_ERR_ROML
err_chain:
    bne init_done
++  lda #$e5                            ; ROMH: $E555/$E2AA/$E000
    sta D1+2
    sta D3+2
    lda #$e2
    sta D2+2
    lda #$e0
    sta D4+2
    sta D5+2
    sta D6+2
    jsr JT
    cpy #$01
    bne +
    cmp #$a4
    beq ++
+   lda #3                              ; EAPI_ERR_ROMH
    bne init_done
++  ; resident code -> RES
    clc
    lda #<(res_src - base)
    sta ZP
    lda #>(res_src - base)
    adc V_BASE
    sta ZP+1
    ldy #RES_LEN - 1
-   lda (ZP),y
    sta RES,y
    dey
    bpl -
    ; jump table: JMP base + offset
    clc
    lda #<(jtab - base)
    sta ZP
    lda #>(jtab - base)
    adc V_BASE
    sta ZP+1
    ldx #0
    ldy #0
-   lda #$4c
    sta JT,x
    lda (ZP),y
    sta JT+1,x
    iny
    lda (ZP),y
    clc
    adc V_BASE
    sta JT+2,x
    iny
    inx
    inx
    inx
    cpx #30
    bne -
    lda #0                              ; bank 0, length 0
    sta V_BANK
    sta V_LEN0
    sta V_LEN1
    sta V_LEN2
init_done:
    ; A = 0 or error code
    sta V_ERR
    lda #0
    sta EF_BANK
    lda #CTRL_16K
    sta EF_CTRL
    pla
    sta ZP+1
    pla
    sta ZP
    pla                                 ; caller's flags, C from the result
    and #$fe
    ldx V_ERR
    beq +
    ora #1
+   pha
    lda V_ERR
    bne +
    lda #$a4                            ; device id
    ldx #$01                            ; manufacturer id
    ldy #$40                            ; 64 banks
+   plp
    rts

jtab:
    !word f_write - base, f_erase - base, f_setbank - base, f_getbank - base
    !word f_setptr - base, f_setlen - base, f_readinc - base, f_writeinc - base
    !word f_slot - base, f_slot - base

; ---------------------------------------------------------------------------
; EAPIWriteFlash: A value, XY address ($8xxx/$9xxx ROML, $Exxx/$Fxxx ROMH)
f_write:
    php
    sei
    stx V_TLO
    sty V_THI
    pha
    lda #0
    beq write2

; EAPIWriteFlashInc: A value, at the pointer
f_writeinc:
    php
    sei
    pha
    lda V_PTRLO
    sta V_TLO
    lda V_PTRHI
    sta V_THI
    lda #1
write2:
    sta V_KIND
    pla
    sta V_VAL
    sta V_EXP
    sta V_RET
    lda V_BANK
    sta V_OPBANK
    lda #$a0
    bne common

; EAPIEraseSector: A bank, Y $80 (ROML) or $A0/$E0 (ROMH)
f_erase:
    php
    sei
    sta V_RET
    sta V_OPBANK
    sty V_THI
    lda #0
    sta V_TLO
    sta V_KIND
    lda #$30
    sta V_VAL
    lda #$ff
    sta V_EXP
    lda #$80

common:
    sta V_CMD
    stx V_X
    sty V_Y
    lda V_THI
    cmp #$80
    bcc bad
    cmp #$a0
    bcc chip_lo
    cmp #$c0
    bcc chip_hi
    cmp #$e0
    bcc bad
chip_hi:
    ora #$40                            ; $A000-$BFFF -> $E000-$FFFF (Ultimax view)
    ldx #$e5
    ldy #$e2
    bne go
chip_lo:
    ldx #$85
    ldy #$82
go:
    sta R_TGT+2
    sta R_RD1+2
    sta R_RD2+2
    lda V_TLO
    sta R_TGT+1
    sta R_RD1+1
    sta R_RD2+1
    stx R_U1+2
    stx R_U3+2
    stx R_U4+2
    sty R_U2+2
    sty R_U5+2
    lda V_OPBANK
    sta EF_BANK
    jsr R_OP                            ; A = data once the algorithm has ended
    ldx V_BANK
    stx EF_BANK
    cmp V_EXP
    bne bad                             ; error: the pointer is not advanced
    lda #0
    beq set_err
bad:
    lda #0
    sta V_KIND
    lda #1
    bne set_err

; EAPIReadFlashInc: A = byte at the pointer, C = EOF
f_readinc:
    php
    stx V_X
    sty V_Y
    lda V_PTRLO
    sta R_READ+1
    lda V_PTRHI
    sta R_READ+2
    jsr R_READ
    sta V_RET
    lda #1
    sta V_KIND
    lda V_LEN0
    ora V_LEN1
    ora V_LEN2
    beq +                               ; EOF: A = 0 -> V_ERR = 1
    lda V_LEN0
    bne ++
    lda V_LEN1
    bne +++
    dec V_LEN2
+++ dec V_LEN1
++  dec V_LEN0
    lda #1                              ; not EOF -> V_ERR = 0
+   eor #1
set_err:
    sta V_ERR
exit:
    lda V_KIND
    beq fin
    ; advance the pointer
    inc V_PTRLO
    bne fin
    inc V_PTRHI
    lda V_PTRHI
    cmp #$a0
    beq end_roml
    cmp #$c0
    bne fin
    lda #$80                            ; end of ROMH: next bank, ROML (lhlh) ...
    ldx V_MODE
    cpx #$d4
    bne +
    lda #$a0                            ; ... or ROMH (hhhh)
+   sta V_PTRHI
    bne next_bank
end_roml:
    lda V_MODE
    cmp #$b0
    bne fin                             ; lhlh: continue at $A000 in the same bank
    lda #$80                            ; llll: next bank, ROML
    sta V_PTRHI
next_bank:
    inc V_BANK
    lda V_BANK
    sta EF_BANK
fin:
    ldx V_X
    ldy V_Y
    plp
    lsr V_ERR                           ; C = error/EOF
    lda V_RET                           ; Z/N = returned value
    rts

; EAPISetBank: A bank
f_setbank:
    php
    sta V_BANK
    sta EF_BANK
    plp
    rts

; EAPIGetBank: A = bank
f_getbank:
    lda V_BANK
    rts

; EAPISetPtr: A bank mode, XY address
f_setptr:
    php
    sta V_MODE
    stx V_PTRLO
    sty V_PTRHI
    plp
    rts

; EAPISetLen: XYA length
f_setlen:
    php
    stx V_LEN0
    sty V_LEN1
    sta V_LEN2
    plp
    rts

; EAPISetSlot / EAPIGetSlot: a single slot
f_slot:
    rts

; ---------------------------------------------------------------------------
; Chip detection, runs at $DF80 in Ultimax mode: autoselect, Y = manufacturer,
; A = device id. EAPIInit patches the addresses for the ROMH chip.
detect_src:
!pseudopc JT {
    lda #CTRL_ULTI_Q
    sta EF_CTRL
    lda #$aa
D1: sta $8555
    lda #$55
D2: sta $82aa
    lda #$90
D3: sta $8555
D4: ldy $8000
D5: lda $8001
    ldx #$f0
D6: stx $8000
    ldx #CTRL_16K
    stx EF_CTRL
    rts
}
DETECT_LEN = * - detect_src

; ---------------------------------------------------------------------------
; Resident code at RES: one program/erase command with the chip in Ultimax mode.
; The target and unlock addresses are patched by the caller. Returns A = data
; read once the embedded algorithm has ended (toggle bit DQ6 stopped).
res_src:
!pseudopc RES {
R_OP:
    lda #CTRL_ULTI
    sta EF_CTRL
    lda #$aa
R_U1:
    sta $8555
    lda #$55
R_U2:
    sta $82aa
    lda V_CMD
R_U3:
    sta $8555
    cmp #$80
    bne +
    lda #$aa
R_U4:
    sta $8555
    lda #$55
R_U5:
    sta $82aa
+   lda V_VAL
R_TGT:
    sta $ffff
-
R_RD1:
    lda $ffff
R_RD2:
    cmp $ffff
    bne -
    ldx #CTRL_16K
    stx EF_CTRL
    rts
R_READ:
    lda $ffff
    rts
}
RES_LEN = * - res_src

!if * - base > $300 { !error "EAPI driver larger than 768 bytes" }
!if RES + RES_LEN > V_BASE { !error "resident code overlaps V_BASE" }
