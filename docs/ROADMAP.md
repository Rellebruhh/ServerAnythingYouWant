# Roadmap

**Goal:** turn a device you already own into a home server in a click, instead of
renting one. Scan the device, choose how much RAM to give, and publish your site or
app over encrypted connections.

## Decisions

| Decision | Choice | Why |
|---|---|---|
| First devices | Linux PCs, Arduino UNO Q, Raspberry Pi | One Linux program covers all three |
| First use | Your own website or app | The most direct replacement for a rented server |
| Language | Rust, with no hand-written C | Memory safety. C enters only through well-maintained libraries |
| Interface | One web dashboard built into the program | The same screen works on a PC and a board with no monitor |
| Containers | Rootless Podman | Hosted apps never run as the system's administrator |
| Device to device | [iroh](https://github.com/n0-computer/iroh) | Encrypted end to end, and always direct |
| Speed control | BBR, with a correction of ours | Small messages stay quick during large transfers |
| Phones | An Android app around the same program, for websites only | Android has no containers, and no app can limit another program. So each website limits itself |
| Public links | The user's own Tailscale Funnel, in a container for each server | Decrypts only on the user's device, and has a free plan. Reaches that one server only |
| Running cost | $0 for the project and for users | No servers of ours in the middle |

iPhones and iPads can't be hosts, because iOS suspends background apps.

## Milestones

| # | Milestone | Done when |
|---|---|---|
| 0 | Foundation | A pull request with a fake secret and a vulnerable package is blocked |
| 1 | Scan and RAM budget | Tests cover 512 MB to 64 GB, and results match real devices |
| 2 | Run a server | RAM limits hold, and hosted apps can't reach the home network |
| 3 | Dashboard | Someone who isn't technical gets a site running without a terminal |
| 4 | Connect | A site opens on mobile data, and a removed device is cut off |
| 5 | Boards | An UNO Q goes from plugged in to hosting with no monitor |
| 6 | Linux beta | Install, upgrade and uninstall keep the user's data intact |
| 7 | Android | 72 hours with the screen off, with battery heat protection |
| 8 | Windows and Mac | The tests from milestones 2 to 4 pass on each |

**Built so far:** milestones 0 to 3, and parts of three more. Of milestone 4, pairing,
the encrypted connection and the public link work. The real Tailscale was tested only up
to the sign-in, and everything after that with a stand-in. So a real account and a test
on mobile data are still open. The dashboard can't make a server public yet, and doesn't
show which ones are. Of milestone 5, the setup of a board works over USB and SSH, and
the device that did it can run servers there and make them public. Every change is tried
with a virtual board that is like a new UNO Q, but nobody has tried a real one yet. Of
milestone 6, the package works, and every change is tried on fresh Debian and Ubuntu
systems, on Debian also with apps and public links. There is no release yet, and nobody
has tested it at home, or watched someone who isn't technical use the dashboard. Of
milestone 7, the app hosts websites for paired devices. Every change is tried with emulators of
Android 8 and Android 16, which also overheat, sleep, restart and update. Still open are a
real phone, and the 72 hours.

A device is listed as supported only after someone has tested it on real hardware.
Raspberry Pi stays experimental until then.
