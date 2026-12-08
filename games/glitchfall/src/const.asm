; GLITCHFALL – constants, memory map and zero page
; MIT licence, see ../LICENSE

; ---------------------------------------------------------------- memory map
; VIC bank 3 ($C000-$FFFF); KERNAL and BASIC are banked out ($01 = $35).
SCREEN      = $c000             ; game screen
TSCREEN     = $c400             ; title screen
CHARSET     = $c800             ; game charset (2 KB)
TCHARSET    = $d000             ; title charset (RAM under I/O)
SPRITES     = $e000             ; sprite data
SPRPTR      = SCREEN + $3f8
TSPRPTR     = TSCREEN + $3f8
SPR0        = (SPRITES - $c000) / 64   ; pointer of sprite 0
COLRAM      = $d800
COLOFF      = COLRAM - SCREEN   ; screen address + COLOFF = colour RAM address

D018_GAME   = $02               ; screen $C000, charset $C800
D018_GLITCH = $04               ; screen $C000, title charset $D000
D018_TITLE  = $14               ; screen $C400, charset $D000

; ----------------------------------------------------------------- screen
; Playfield rows 0-21, row 22 = copper bar, rows 23-24 = HUD.
PF_ROWS     = 22
BAR_ROW     = 22
HUD_ROW     = 23
BLANK       = 32                ; space

; raster lines
LINE_TOP    = 40                ; top IRQ (upper border, before the first bad line)
LINE_HUD    = 222               ; copper bar + HUD split
LINE_BAR    = 227               ; first line of the copper bar (row 22)
LINE_BOTTOM = 251               ; frame IRQ (lower border)
SPR_YMAX    = 204               ; lowest sprite Y the multiplexer shows

; char codes
CH_STAR     = 64                ; 24 star chars 64-87
NSTARS      = 24
CH_LIFE     = 88                ; 2 chars
CH_GLITCH   = 90                ; 6 noise chars 90-95
CH_ENEMY    = 96                ; 4 types × 4 chars
CH_SOLID    = 127

; colours
BLACK = 0 : WHITE = 1 : RED = 2 : CYAN = 3 : PURPLE = 4 : GREEN = 5 : BLUE = 6
YELLOW = 7 : ORANGE = 8 : BROWN = 9 : LRED = 10 : DGREY = 11 : GREY = 12
LGREEN = 13 : LBLUE = 14 : LGREY = 15

; ------------------------------------------------------- virtual sprites
; Every object owns the virtual sprite with its own index (fixed slots).
NV          = 32
V_PLAYER    = 0
V_PSHOT     = 1                 ; 1-4 player shots
N_PSHOT     = 4
V_ESHOT     = 5                 ; 5-12 enemy shots
N_ESHOT     = 8
V_FLY       = 13                ; 13-24 flying enemies
N_FLY       = 12
V_FX        = 25                ; 25-31 explosions, chip, popups
N_FX        = 7

; ------------------------------------------------------------- zero page
zp_a        = $02               ; IRQ register saves
zp_x        = $03
zp_y        = $04
frame       = $05               ; frame counter (bottom IRQ)
frame_hi    = $06
mnext       = $07               ; next display entry the multiplexer programs
mend        = $08               ; end of the shown display list
mshow       = $09               ; base of the shown list (0 / 32)
mbuild      = $0a               ; base of the list being built
mbuilt      = $0b               ; a new list is ready
mcount      = $0c               ; entries in the built list
d016_pf     = $0d               ; playfield $D016 (XSCROLL)
d011_pf     = $0e               ; playfield $D011 (YSCROLL, shake)
border      = $0f
tmp0        = $10
tmp1        = $11
tmp2        = $12
tmp3        = $13
tmp4        = $14
tmp5        = $15
ptr0        = $16               ; 2 bytes
ptr1        = $18               ; 2 bytes
ptr2        = $1a
ptr3        = $1c
rnd_lo      = $1e
rnd_hi      = $1f
joy         = $20               ; joystick bits, active high: 0 up 1 down 2 left 3 right 4 fire
joy_old     = $21
joy_new     = $22               ; pressed this frame
xs_pf       = $23               ; playfield XSCROLL (0-7)
game_mode   = $24               ; 0 title, 1 game
irq_hud_col = $25               ; copper bar phase
sort_i      = $26
sort_key    = $27
sort_idx    = $28
bar_phase   = $29
shake       = $2a               ; screen shake frames left
flash       = $2b               ; border flash frames left

; more zero page (enemies, maths)
pxl         = $30               ; object pixel position (signed 16 bit)
pxh         = $31
pyl         = $32
pyh         = $33
dxl         = $34               ; differences for atan2
dxh         = $35
dyl         = $36
dyh         = $37
fx          = $38               ; formation sway 0..56 px
fxf         = $39               ; fraction
fxdir       = $3a               ; 0 right, 1 left
fcoarse     = $3b               ; fx >> 3
form_dirty  = $3c
gstate      = $3d               ; game state (GS_…)
gtimer      = $3e               ; frames in the state
gtimer_hi   = $3f
anim_frame  = $40               ; enemy animation frame 0/1
spawn_group = $41               ; next entry group
spawn_timer = $42
dive_timer  = $43
wave        = $44               ; wave number - 1 (binary)
alive       = $45               ; enemies left this wave
incoming    = $46               ; enemies still entering
bonus_hits  = $47
tmp6        = $48
tmp7        = $49
death_timer = $4a
e_entry     = $4b
e_path      = $4c
e_mir       = $4d
e_obj       = $4e
e_slot      = $4f
e_fly       = $50
e_shot      = $51
e_force     = $52
e_esc       = $53
e_lead      = $54
bonus       = $55               ; 1 in a bonus round
spawn_idx   = $56
spawn_ptr   = $57               ; 2 bytes
dive_max    = $59
dive_base   = $5a
eshot_max   = $5b
eshot_speed = $5c
fire_gap    = $5d
gframes     = $5e               ; logic frames done (2 bytes; frame − gframes = frames dropped)
st_lastxs   = $60
st_dxs      = $61
st_lite     = $62               ; 1: frame started late, stars hold still
stale       = $63               ; frames that showed no new sprite list (stutter)
snd_ptr     = $64               ; sound player (IRQ only), 2 bytes
snd_t0      = $66
snd_t1      = $67
snd_fl      = $68
snd_fh      = $69
