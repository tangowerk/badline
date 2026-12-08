; GLITCHFALL – HUD (rows 23-24): score, lives, high score, wave

HUD_SCORE = SCREEN + 24 * 40 + 2
HUD_LIVES = SCREEN + 24 * 40 + 10
HUD_HIGH  = SCREEN + 24 * 40 + 17
HUD_WAVE  = SCREEN + 24 * 40 + 33

!zone hud_init
hud_init
        ldx #37
-       lda hud_labels,x
        sta SCREEN + 23 * 40 + 1,x
        lda hud_label_col,x
        sta COLRAM + 23 * 40 + 1,x
        lda #BLANK
        sta SCREEN + 24 * 40 + 1,x
        lda hud_value_col,x
        sta COLRAM + 24 * 40 + 1,x
        dex
        bpl -
        lda #1
        sta hud_dirty
        rts

!zone hud_labels
hud_labels
        !scr " score         high           wave    "
!zone hud_label_col
hud_label_col
        !fill 15, CYAN
        !fill 15, PURPLE
        !fill 8, BLUE
!zone hud_value_col
hud_value_col
        !fill 8, WHITE
        !fill 7, LBLUE & 7
        !fill 15, YELLOW
        !fill 8, WHITE

!zone hud_update
hud_update
        lda hud_dirty
        bne +
        rts
+       lda #0
        sta hud_dirty
        ; score
        ldx #0
        ldy #0
-       lda score,x
        lsr
        lsr
        lsr
        lsr
        ora #$30
        sta HUD_SCORE,y
        iny
        lda score,x
        and #$0f
        ora #$30
        sta HUD_SCORE,y
        iny
        inx
        cpx #3
        bne -
        ; high score
        ldx #0
        ldy #0
-       lda hiscore,x
        lsr
        lsr
        lsr
        lsr
        ora #$30
        sta HUD_HIGH,y
        iny
        lda hiscore,x
        and #$0f
        ora #$30
        sta HUD_HIGH,y
        iny
        inx
        cpx #3
        bne -
        ; wave (BCD)
        lda wave_bcd
        lsr
        lsr
        lsr
        lsr
        ora #$30
        sta HUD_WAVE
        lda wave_bcd
        and #$0f
        ora #$30
        sta HUD_WAVE + 1
        ; lives: one icon (2 chars) per spare ship, up to 3
        ldx #0
        ldy #0
-       lda #BLANK
        sta tmp0
        sta tmp1
        cpy lives
        bcs +
        lda #CH_LIFE
        sta tmp0
        lda #CH_LIFE + 1
        sta tmp1
+       lda tmp0
        sta HUD_LIVES,x
        lda tmp1
        sta HUD_LIVES + 1,x
        inx
        inx
        iny
        cpy #3
        bne -
        rts

; Add the BCD amount A (low two digits) + X (next two digits) to the score;
; keeps the high score and grants an extra ship at 30000 and every 70000.
!zone add_score
add_score
        sed
        clc
        adc score + 2
        sta score + 2
        txa
        adc score + 1
        sta score + 1
        lda #0
        adc score
        sta score
        cld
        lda #1
        sta hud_dirty
        ; extra ship: score ≥ next_life (BCD, two high bytes)
        lda score
        cmp next_life
        bcc .hi
        bne .extra
        lda score + 1
        cmp next_life + 1
        bcc .hi
.extra  inc lives
        jsr sfx_extra
        sed
        lda next_life
        clc
        adc #$07                ; +70000
        sta next_life
        cld
.hi     ; high score
        lda score
        cmp hiscore
        bcc .done
        bne .new
        lda score + 1
        cmp hiscore + 1
        bcc .done
        bne .new
        lda score + 2
        cmp hiscore + 2
        bcc .done
.new    lda score
        sta hiscore
        lda score + 1
        sta hiscore + 1
        lda score + 2
        sta hiscore + 2
.done   rts
