---
title: "Dev Guide"
---

## Architecture

The firmware's single program, `dphone`, is installed as `/sbin/init`.  How the program is started selects the role.

| Component | Description |
| --- | --- |
| Init role | `dphone` as process 1.  Mounts the file systems, loads the kernel modules, feeds the hardware watchdog, and starts and supervises the main role. |
| Main role | `dphone main`: the user interface, SIP, audio, the DPMA client, the app runtime, the web interface, and the SSH server. |
| Early-boot stage | `opendeskphone-early`, built into the D40 thru D70's kernel image.  Runs before the root file system is mounted, and counts the boots of a newly installed image.  The Yealink T5x series has `odp-t5x-early`, for a [trial of one boot](firmware-updates.mdx#t5x-trial-boot). |
| nvdata | The flash partition at `/nvdata` that survives updates: the settings, the SSH keys, the installed apps, and the MAC address.  Shared by both firmware banks and by stock firmware. |
| EFF image | A firmware image file (`.eff`) for one model, in the stock firmware's image format. |
