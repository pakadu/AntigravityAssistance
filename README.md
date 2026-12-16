# AntigravityCaller

Hey guys! I built this little tool for myself with the help of AI since I don't know much Rust. I just wanted something ultra-lightweight running silently in the background that opens Antigravity with my voice, jumps straight to the chat prompt (`Ctrl+L`), and toggles the mic (`Ctrl+M`) so I can start speaking right away without touching the keyboard.

Say **"Hey Antigravity"** anywhere on your PC to play a subtle chime, launch or bring Antigravity to the foreground cleanly, focus the chat (`Ctrl+L`), and start voice dictation (`Ctrl+M`).
---

## Quick Install (Windows 11)

1. Download **`AntigravityCaller.zip`** from **Releases**.
2. *(Recommended)* Right-click `AntigravityCaller.zip` → **Properties** → check **Unblock** → **OK**, then extract the ZIP to a folder.
3. Run **`INSTALL.bat`**:
   - Installs `AntigravityCaller.exe` and `config.ini` to `C:\Tools\AntigravityCaller\`.
   - Registers auto-start on Windows boot (`shell:startup\AntigravityCaller.lnk`).
   - Opens the local voice calibration wizard (`--enroll`) asking you to say **"Hey Antigravity"** 5 times.
   - Automatically starts `AntigravityCaller` in your system tray once calibrated.

> **Note about Windows SmartScreen:** Because the binary is unsigned, Windows Defender SmartScreen may show *"Windows protected your PC"* once on `INSTALL.bat` if you didn't unblock the ZIP first. Click **More info → Run anyway**. The installer automatically strips `Zone.Identifier` from the installed `.exe` so it won't prompt again.

---

## System Tray Menu

Right-click the mint microphone icon in your system tray:
- **Pause / Resume Listening** *(or double-click the tray icon)*
- **Test: Hey Antigravity** — triggers the sound, launch/focus, and `Ctrl+L` → `Ctrl+M` manually
- **Re-record Wake Word (`--enroll`)** — recalibrates `hey_antigravity.rpw`
- **Reload Config** — reloads `C:\Tools\AntigravityCaller\config.ini` live without restarting
- **Exit**

---

## Configuration (`C:\Tools\AntigravityCaller\config.ini`)

```ini
Threshold=0.5
MinScores=8
CooldownMs=2000
SoundVolume=0.35
```

- **`Threshold`** (`0.0`–`1.0`): Wake-word sensitivity (`0.5` balanced default; raise to `0.55` to be stricter, lower to `0.45` if missed often).
- **`MinScores`**: Consecutive matching frames required before firing.
- **`CooldownMs`**: Minimum delay between triggers in milliseconds.
- **`SoundVolume`** (`0.0`–`1.0`): Volume of the opening chime (`0.35` = 35%, `0.0` = muted).

---

## Building From Source

Requires Rust (`rustup`) on Windows 11 (MSVC or GNU toolchain):

```powershell
cargo test
cargo build --release
```

The release binary is output to `target\release\AntigravityCaller.exe` (with the embedded icon from `assets\app.ico` if Windows SDK `rc.exe` or `windres` is available).

To cross-compile from Linux (`x86_64-pc-windows-gnu` + MinGW):

```bash
cargo test
cargo build --release --target x86_64-pc-windows-gnu
```

---

## Logs & Troubleshooting

Logs are stored locally (max 64 KB rotating) at:
`C:\Tools\AntigravityCaller\antigravity_caller.log`

To reset your voice model cleanly, right-click the tray icon and choose **Re-record Wake Word (`--enroll`)**, or run:
```powershell
C:\Tools\AntigravityCaller\AntigravityCaller.exe --enroll
```

## License

[MIT](LICENSE)
