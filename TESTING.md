# Testing badline

Thanks for testing! badline is a cycle-exact C64 emulator in early development.
Until version 1.0 every build is a tester build: it has a **Tester feedback** page
that collects what you notice into one ZIP file for you to send. Nothing is sent
automatically.

## 1. Install

Download the file for your system from the
[releases page](https://github.com/tangowerk/badline/releases) (newest version at
the top):

| System | File |
|---|---|
| Windows (most PCs) | `badline-<version>-x86_64-pc-windows-msvc.zip` |
| Windows on ARM | `badline-<version>-aarch64-pc-windows-msvc.zip` |
| Mac with Apple chip (M1 …) | `badline-<version>-aarch64-apple-darwin.tar.gz` |
| Mac with Intel chip | `badline-<version>-x86_64-apple-darwin.tar.gz` |
| Debian / Ubuntu | `badline_<version>_amd64.deb` |
| Arch Linux | `yay -S badline-bin` |
| Other Linux | `badline-<version>-x86_64-unknown-linux-gnu.tar.gz` |

- **Windows**: unpack the ZIP into a folder of its own and start `badline.exe`.
  SmartScreen may warn because the program is not signed: *More info* → *Run
  anyway*. A console window opens next to the emulator – leave it open, it shows
  messages that help when something goes wrong.
- **macOS**: unpack, then once in Terminal: `xattr -d com.apple.quarantine badline`
  (or allow it under *System Settings → Privacy & Security*).
- **Linux**: install the package; badline is then in the app menu.

On the first start badline asks for the Commodore ROMs and can download them for
you (*Download*).

## 2. First steps

- **F12** (or the gamepad's guide button) opens the menu. Arrows move, RETURN
  chooses, ESC goes back, TAB switches tabs. The help line at the bottom explains
  the chosen row.
- Drop a C64 file (`.d64`, `.prg`, `.t64`, `.tap`, `.crt`, `.sid`, also inside a
  `.zip`) onto the window – it starts by itself.
- **F11** fullscreen, **F10** warp, **Ctrl+F12** reset.
- Joysticks: gamepads work right away (A fire, B jump, X autofire, Y SPACE). Change
  this in **INPUT → Pad 1**; the live test there shows what the C64 gets. The
  numpad is joystick too.

## 3. Display check (important)

badline tries to show the C64's 50 frames per second perfectly smoothly on your
display. Whether that works depends on the display, graphics card and system –
exactly what we cannot test ourselves.

1. Start a game or demo with movement (a scrolling text is ideal) and watch it
   for a minute in a window and in fullscreen (F11).
2. Does it run smoothly, or do you see jerks, tearing (a horizontal cut through
   the picture) or flicker? Does the sound crackle?
3. Press **Alt+D** (or **VIDEO → Display setup**) and then **A** for the test
   assistant. It shows a moving test picture with each strategy in turn; answer
   with **1** smooth, **2** judders, **3** tearing, **4** flickers (**S** skips).
   At the end badline picks the best one. ESC leaves the setup.

The measurements of the setup go into the feedback package automatically.

## 4. Report what you notice

Open **F12 → SYSTEM → TESTER FEEDBACK → Feedback**.

- **New topic** – one per thing you noticed. badline stores a picture of the
  current C64 screen and the running program with it, so open the topic *while* the
  problem is on screen. Fill in:
  - *Title* – a few words,
  - *What happened* – what you saw or heard,
  - *Expected* – what should have happened.
- Something happened that is hard to describe? Press **Alt+Shift+V**: badline
  saves the last 30 seconds as a video (MP4) into the screenshot folder. Send it
  along with the package.
- If badline crashes, it saves a crash report by itself and tells you on the next
  start; you don't need to do anything.
- **Make the package** writes `badline-feedback-<date>-<time>.zip` into the
  screenshot folder. It holds your topics with their pictures, the crash reports
  and a system report (badline version, operating system, CPU, graphics, display
  measurements, settings). Folder names, recent files and the modem phone book are
  left out. You can look into the ZIP before sending it.
- **Show the package** shows the ZIP in your file manager.
- Send the ZIP to the person who asked you to test (e-mail, messenger – whatever
  you agreed on). With a GitHub account you can also attach it to a new
  [issue](https://github.com/tangowerk/badline/issues).
- **Start over** clears the topics and crash reports after you sent them.

## 5. Checklist

Whatever you get to – every answer helps, "works" too:

- [ ] badline starts, the ROM download works.
- [ ] A game from a `.d64` starts by drag and drop.
- [ ] Movement is smooth in a window and in fullscreen (section 3).
- [ ] Display setup test assistant run once.
- [ ] Sound is clean (no crackling, no drift after a few minutes).
- [ ] Gamepad works, the pad page shows your buttons.
- [ ] Keyboard: typing in BASIC works (`PRINT "HELLO"`), also with your keyboard
      layout.
- [ ] Save state and load it again (F12 → STATES).
- [ ] Quit and restart: settings are kept.
- [ ] Feedback package made and sent.

Please also note your display (model, refresh rate, e.g. 60 Hz / 144 Hz, VRR /
FreeSync / G-Sync on or off) in a topic – the system report sees only part of it.
