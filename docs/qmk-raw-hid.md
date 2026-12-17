# QMK Raw HID Protocol (`v1`)

Key Companion supports a direct **QMK Raw HID** input backend (`Usage Page 0xFF60`, `Usage 0x0061`) as an alternative to the `F13`–`F24` Windows keyboard hook.

Because Raw HID bypasses the Windows keyboard pipeline entirely, fullscreen games, `DirectInput` exclusive mode, elevated (Admin) games under UIPI, and anti-cheat keyboard hooks cannot intercept or block your rotary encoders.

---

## Wire Format (32 bytes, device → host)

QMK's Raw HID endpoint uses fixed 32-byte reports (`RAW_EPSIZE = 32`). Keyboards with `VIA_ENABLE = yes` share this same `0xFF60:0x0061` interface, so Key Companion frames its packets with a two-byte `"KC"` magic header (`0x4B, 0x43`) that sits outside VIA (`0x00..=0x3F`), Keychron Launcher (`0x90..=0xBF`), and Vial (`0xFE..=0xFF`) command ranges. Any report that does not match this header is ignored cleanly.

| Byte(s) | Field | Value / Range | Description |
| :---: | :--- | :--- | :--- |
| `0` | Magic 0 | `0x4B` (`'K'`) | Protocol header byte 0 |
| `1` | Magic 1 | `0x43` (`'C'`) | Protocol header byte 1 |
| `2` | Version | `0x01` | Protocol version (`1`) |
| `3` | Message type | `0x01` | `0x01` = Knob event (`0x02..=0x7F` reserved device→host; `0x80..=0xFF` reserved host→device) |
| `4` | Knob ID | `0x01..=0x03` | `0x01` = `Q11 Left`, `0x02` = `Q11 Right`, `0x03` = `Q0` (`0x04..=0x0F` reserved) |
| `5` | Action | `0x01..=0x03` | `0x01` = Turn CCW, `0x02` = Turn CW, `0x03` = Press (`0x04` = Release reserved) |
| `6` | Delta | `0x01..=0x10` | Step count for turns (`0x00` is treated as `1`, clamped to `1..=16`; `0x00` for Press) |
| `7..31` | Padding | `0x00` | Zero-padded to 32 bytes |

### Complete Action Table

| Knob | Action | Bytes `0..7` (hex, followed by 25 × `0x00`) |
| :--- | :--- | :--- |
| **Q11 Left** | Turn CCW (`-1`) | `4B 43 01 01 01 01 01` |
| **Q11 Left** | Turn CW (`+1`) | `4B 43 01 01 01 02 01` |
| **Q11 Left** | Press | `4B 43 01 01 01 03 00` |
| **Q11 Right** | Turn CCW (`-1`) | `4B 43 01 01 02 01 01` |
| **Q11 Right** | Turn CW (`+1`) | `4B 43 01 01 02 02 01` |
| **Q11 Right** | Press | `4B 43 01 01 02 03 00` |
| **Q0** | Turn CCW (`-1`) | `4B 43 01 01 03 01 01` |
| **Q0** | Turn CW (`+1`) | `4B 43 01 01 03 02 01` |
| **Q0** | Press | `4B 43 01 01 03 03 00` |

---

## Recommended QMK Custom Keycode Convention

When using `VIA_ENABLE = yes` and `ENCODER_MAP_ENABLE = yes`, define nine custom keycodes starting at `SAFE_RANGE` (which maps to VIA's `USER00`–`USER08`, `0x7E40`–`0x7E48`) and dispatch them on `record->event.pressed` inside `process_record_user()`:

| Custom Keycode | VIA User Key | Knob | Action |
| :--- | :--- | :--- | :--- |
| `KC_COMP_Q11L_CCW` | `USER00` (`0x7E40`) | Q11 Left (`0x01`) | Turn CCW (`0x01`) |
| `KC_COMP_Q11L_CW` | `USER01` (`0x7E41`) | Q11 Left (`0x01`) | Turn CW (`0x02`) |
| `KC_COMP_Q11L_PRESS` | `USER02` (`0x7E42`) | Q11 Left (`0x01`) | Press (`0x03`) |
| `KC_COMP_Q11R_CCW` | `USER03` (`0x7E43`) | Q11 Right (`0x02`) | Turn CCW (`0x01`) |
| `KC_COMP_Q11R_CW` | `USER04` (`0x7E44`) | Q11 Right (`0x02`) | Turn CW (`0x02`) |
| `KC_COMP_Q11R_PRESS` | `USER05` (`0x7E45`) | Q11 Right (`0x02`) | Press (`0x03`) |
| `KC_COMP_Q0_CCW` | `USER06` (`0x7E46`) | Q0 (`0x03`) | Turn CCW (`0x01`) |
| `KC_COMP_Q0_CW` | `USER07` (`0x7E47`) | Q0 (`0x03`) | Turn CW (`0x02`) |
| `KC_COMP_Q0_PRESS` | `USER08` (`0x7E48`) | Q0 (`0x03`) | Press (`0x03`) |

Notes for QMK firmware authors:
- `VIA_ENABLE = yes` automatically enables `RAW_ENABLE = yes`. Do **not** define your own `raw_hid_receive()` when VIA is enabled — only call `raw_hid_send(report, sizeof(report))` from `process_record_user()`.
- Emit the report only when `record->event.pressed` is `true` and return `false` so no regular keyboard scancode is sent to Windows.
- Because VIA stores dynamic keymaps in EEPROM, flashing new default bindings requires either clearing EEPROM once or assigning `USER00`–`USER08` in VIA.

---

## Enabling QMK Raw HID in Key Companion

### Settings Window
1. Open **Key Companion** from the system tray.
2. Scroll to the **Input backend** card and click **QMK Raw HID**.
3. Optionally check specific keyboards under **Connected devices** to restrict input to those VID:PIDs, or leave all unchecked to listen on every connected QMK Raw HID device.

### `config.toml`
```toml
[input]
backend = "raw_hid"
```

---

## Testing Your Firmware

Use the CLI monitor to verify Raw HID packets live after flashing:

```powershell
key-companion list-hid
key-companion monitor-hid
```

Turning `Q11 Left` clockwise should print:

```text
[3434:01E0 (Keychron Q11)] Q11 Left turn +1 | 4B 43 01 01 01 02 01 00 00 00 00 00 ...
```
