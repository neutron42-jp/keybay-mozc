# Keybay Mozc Module

Standalone Mozc module repository for **Keybay** connecting to your existing `mozc_server` while separating all Keymap & Layout customization into hot-swappable Keybay slots.

## Import into Keybay

```bash
keybayctl import https://github.com/neutron42-jp/keybay-mozc.git
# or from local directory:
keybayctl import ~/dev/keybay/modules/mozc
```

## Provides
- `mozc.preedit` — `mozc_server` romaji / kana preedit buffer
- `mozc.segmenter` — `mozc_server` morphological segmentation
- `mozc.converter` — Full `mozc_server` candidate conversion, paging, prediction & learning
- `mozc.keymap` — Customizable keybindings separated cleanly from Mozc core logic
- `mozc.layout` — Standard Mozc preedit / candidate popup / cursor mode indicator
