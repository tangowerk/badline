# Synthetic bank-switching test carts (M8 S1a, checked against x64sc): bank 0 copies a routine to $C000 that selects
# banks 0..N-1, reads $9000+X and prints the bytes to the screen (letters A.., one
# row per pass), then loops. Usage: python3 cartgen.py testdata/carts/synth
import sys, struct, os
out = sys.argv[1]
SEL = {  # hw type, banks, 16K?, select snippet (X = bank)
    'gs':      (15, 8, False, bytes([0x9D, 0x00, 0xDE])),              # STA $DE00,X
    'ocean':   (5, 8, False, bytes([0x8A, 0x8D, 0x00, 0xDE])),         # TXA; STA $DE00
    'dinamic': (17, 8, False, bytes([0xBD, 0x00, 0xDE])),              # LDA $DE00,X
    'funplay': (7, 8, False, bytes([0x8A, 0x0A, 0x0A, 0x0A, 0x8D, 0x00, 0xDE])),  # value = X<<3
    'supergames': (8, 4, True, bytes([0x8A, 0x8D, 0x00, 0xDF])),       # TXA; STA $DF00
}
def routine(sel, n):
    c = bytearray()
    c += bytes([0xA9,0x1B,0x8D,0x11,0xD0, 0xA9,0x14,0x8D,0x18,0xD0, 0xA9,0x06,0x8D,0x21,0xD0, 0xA9,0x0E,0x8D,0x20,0xD0])
    # clear screen + color: LDX #0; loop: LDA #$20; STA $0400,X; STA $0500,X; STA $0600,X; STA $06E8,X; LDA #1; STA $D800,X; ...; INX; BNE loop
    c += bytes([0xA2,0x00])
    loop = len(c)
    c += bytes([0xA9,0x20,0x9D,0x00,0x04,0x9D,0x00,0x05,0x9D,0x00,0x06,0x9D,0xE8,0x06,
                0xA9,0x01,0x9D,0x00,0xD8,0x9D,0x00,0xD9,0x9D,0x00,0xDA,0x9D,0xE8,0xDA, 0xE8])
    c += bytes([0xD0, (loop - (len(c)+2)) & 0xFF])
    # banks: LDX #0; L: <sel>; LDA $9000; STA $0400,X; LDA $9001; STA $0428,X; INX; CPX #n; BNE L
    c += bytes([0xA2,0x00])
    L = len(c)
    c += sel + bytes([0xAD,0x00,0x90,0x9D,0x00,0x04, 0xAD,0x01,0x90,0x9D,0x28,0x04, 0xE8, 0xE0, n])
    c += bytes([0xD0, (L - (len(c)+2)) & 0xFF])
    j = 0xC000 + len(c)
    c += bytes([0x4C, j & 0xFF, j >> 8])
    return bytes(c)
for name, (hw, n, k16, sel) in SEL.items():
    chips = []
    for b in range(n):
        rom = bytearray([0xEA] * (0x4000 if k16 else 0x2000))
        rom[0x1000] = 1 + b          # $9000: A, B, ...
        rom[0x1001] = 0x30 + b       # $9001: 0, 1, ...
        if b == 0:
            boot = bytes([0x09,0x80,0x09,0x80,0xC3,0xC2,0xCD,0x38,0x30,
                          0x78,0xA2,0x00,0xBD,0x00,0x81,0x9D,0x00,0xC0,0xE8,0xD0,0xF7,0x4C,0x00,0xC0])
            rom[:len(boot)] = boot
            r = routine(sel, n)
            rom[0x100:0x100+len(r)] = r
        # Fun Play images number their chips by the $DE00 register value.
        field = ((b << 3) & 0x38) | (b >> 3) if name == 'funplay' else b
        chips.append((field, bytes(rom)))
    h = bytearray(b'C64 CARTRIDGE   ') + struct.pack('>IHH', 0x40, 0x100, hw)
    h += bytes([0, 0 if k16 else 1, 0, 0,0,0,0,0])
    h += name.upper().encode().ljust(32, b'\0')
    for b, rom in chips:
        h += b'CHIP' + struct.pack('>IHHHH', 0x10+len(rom), 0, b, 0x8000, len(rom)) + rom
    open(os.path.join(out, f'synth-{name}.crt'), 'wb').write(h)
    print(name, len(h))
