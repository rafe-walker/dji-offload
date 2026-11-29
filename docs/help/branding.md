---
id: branding
title: Your name and colours on reports
group: Clients and reports
order: 270
commands: []
menu: []
---
# Your name and colours on reports

Reports carry your business name, contact details, and colours. This is the **letterhead** of the PDF.

## How to do it

Each item is one command:

```
dji-offload set brand-name "Example Aerial Imaging"
dji-offload set brand-tagline "Eyes above the property"
dji-offload set brand-url "example.com"
dji-offload set brand-phone "555-0100"
dji-offload set brand-email "hello@example.com"
dji-offload set brand-logo ~/Pictures/logo.png
dji-offload set brand-dark "#1B1F24"
dji-offload set brand-accent "#B08D57"
```

The logo must be a PNG or JPEG. Colours look like `#C9A84C`. The dark colour is the cover and background; the accent colour is for rules, badges, and the parcel outline. The same colours also tint the app's windows.

Library samples carry a watermark of your choosing: `dji-offload set watermark "Example Aerial Imaging"`.

## What you'll see

A one-line confirmation. New reports use the change. Existing reports update when you rebuild them (see "Rebuild a report").

## If something goes wrong

- **It says colours look like `#C9A84C`.** Use a hash sign and six letters or digits.
- **It says the logo is not a file.** Check the path to the logo.
- **It says the logo must be a PNG or JPEG.** Convert it first.
