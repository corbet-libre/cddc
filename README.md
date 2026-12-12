# cddc

<!-- ccid:security:begin (rendered by ccid render; do not edit by hand) -->
**Security and dependencies:** watched by Renovate (with OSV vulnerability alerts); an update is merged only when its tests pass. See the [security policy](SECURITY.md).
<!-- ccid:security:end -->

A DDC/CI sensor for displays. It publishes **which input each display shows** on the session bus, when that changes and
only then. It is layer 1 of a small desk suite (cddc, ckvm, cwhr, cdsk): cddc senses, ckvm decides who owns a device,
cwhr decides where the human is. Nothing in cddc names a desk or a host.

```console
$ cargo build
$ cargo test
$ cddc --config config.json read dell-u4323qe
{"display":"dell-u4323qe","readable":true,"input":27,"label":"USB-C"}
$ cddc --config config.json daemon        # D-Bus: ch.corbet.Cddc1 on the session bus
```

## Events, never an interval

The daemon reads when something may have changed, and for no other reason:

| trigger | source |
|---|---|
| a usb add/remove of a declared device (the dock whose hub follows the monitor's KVM), any drm change | `udevadm monitor` child process, restarted with a backoff; every restart forces one re-read |
| the machine woke up | logind `PrepareForSleep(false)` on the system bus |
| daemon start | once |
| a consumer asks | `Poke()` / `Read(id)` on the bus |

An event burst (a dock enumerating is dozens of events) becomes one read: after a debounce (default 700 ms), never later
than a settle cap (default 3 s) after its first event. After a failed read the display is retried three more times,
one-shot, at 1 s, 2 s and 4 s, and then left alone until the next event. A reading that did not change is not
published; an unreadable display is said once.

## Reading

Displays are selected by **identity** (`ddcutil --model ... --sn ...`), never by i2c bus number (it changes with every
boot and every USB-C port). The answer is looked for on every line of ddcutil's output: ddcutil 3.x prints
`Nothing to read from /sys/class` on stdout ahead of it while its scan meets an invalid display, and a parser that read
the first line only was blind to the laptop's own input (found live 2026-11-10).

## Configuration

JSON, from `--config PATH`, `$CDDC_CONFIG`, `$XDG_CONFIG_HOME/cddc/config.json` or `/etc/cddc/config.json`:

```json
{
  "ddcutil": "/usr/bin/ddcutil",
  "udevadm": "/usr/bin/udevadm",
  "timeout_s": 8,
  "debounce_ms": 700,
  "settle_ms": 3000,
  "displays": [
    { "id": "dell-u4323qe", "ddc_model": "DELL U4323QE", "ddc_serial": "DPMH1P3", "usb_triggers": ["17e9:6000"] }
  ]
}
```

## Bus interface (`ch.corbet.Cddc1`, `/ch/corbet/Cddc1`)

| member | |
|---|---|
| `Displays() -> a(sbu)` | id, readable, input (0 when unreadable or never read) |
| `Read(s id) -> (bu)` | a forced fresh read; an unknown id is an error |
| `Poke()` | re-read everything after the debounce |
| signal `InputChanged(s id, u input, b readable, s cause)` | cause: `start`, `udev`, `resume`, `poke`, `sensor-restart`, `read`, `retry` |

There is deliberately **no way to write an input** (VCP 0x60 set): it could switch the screen away from the host that
is being used, and nothing needs it yet.

## Safety

`#![forbid(unsafe_code)]`; no network; reads one monitor feature; fail-safe is "unreadable", which consumers treat as
"change nothing".

## Releases

Each release is one static Linux binary, `cddc-v<version>-x86_64-unknown-linux-musl`, with a `SHA256SUMS` file, on the
forge's release page. It needs no libraries at run time: download it, compare the checksum, and run it (`cddc --version`
names the release). A release is built from the tagged commit by `.ci/release-build.sh`, only when one is dispatched.

License: LGPL-3.0-only WITH LGPL-3.0-linking-exception, see `LICENSE.md`.
