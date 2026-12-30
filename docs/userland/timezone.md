# Time Zones and Internet Time

> **Libraries:** `libtimezone/` (TZif parser and conversions), `libntp/` (NTP/SNTP)
> **Zone data:** `packages/tzdata/Zoneinfo/` (tzdata 2026f, 52 zones)
> **Image baseline:** `C:\NeoDOS\System\Zoneinfo\` (packed by NeoDev)
> **Update package:** `org.neodos/tzdata` (`kind = "data"`) -> `C:\ProgramData\tzdata\Zoneinfo\`
> **CLI:** `datetime /TZ:<iana>`, `/TZ`, `/ZONES`, `/U`, `/S`
> **NTP service:** `C:\System\Tools\ntpd.nxe` (`ntpd /ONCE` for one-shot sync)

## Model

The RTC is authoritative **UTC**. Local time is derived, never stored:

- **Kernel fallback** (`neodos-kernel/src/cm/timezone.rs`): fixed standard
  offset + DST window with transition hours and an IANA `TimeZoneKeyName` in
  `\Registry\Machine\System\CurrentControlSet\Control\TimeZoneInformation`.
- **Precise conversion** (`libtimezone`): TZif v1–v4 parser (including POSIX
  footer rules for years beyond the transition table), UTC → civil and
  civil → UTC with DST gap/fold handling. Missing/corrupt zone files degrade to
  the kernel fixed offset and then UTC.
- **Updatable tzdata:** `libtimezone` resolves every zone file, catalog and
  version from the installed package first (`C:\ProgramData\tzdata\Zoneinfo`)
  and falls back per file to the image copy (`C:\NeoDOS\System\Zoneinfo`).
  `zones.txt` lists the package's zones for `/ZONES`/`neocfg`; `tzdata.version`
  is shown by `datetime /TZ`. Removing the package restores the baseline.
- **Internet time** (`ntpd`): the auto-start NTP service updates the RTC in UTC
  from `pool.ntp.org`, `time.cloudflare.com` and `time.google.com` (semicolon
  configurable under `Services\Ntpd\Parameters`). On success it publishes
  `State="Synced"` and `LastSync` under `Services\Ntpd\Status`, which also makes
  the wall clock trusted for HTTPS/TLS. `ntpd /ONCE` runs one immediate sync.

## CLI (`datetime`)

```text
datetime                      show local date/time (TZif-backed when configured)
datetime /U                   show UTC
datetime /D | /T              show date or time only
datetime /S <date> <time>     set UTC clock (admin)
datetime /TZ                  show configured IANA zone, UTC offset and tzdata version
datetime /ZONES               list available IANA zones
datetime /TZ:Europe/Madrid    set and persist the timezone (admin)
```

Update the zone database without rebuilding the image:

```text
neoget /UPDATE
neoget /UPGRADE
datetime /TZ                  # shows the installed tzdata version
```

Example (VBox NAT, tzdata `Europe/Madrid`, winter):

```text
C:\>datetime /U
Fecha actual: 29/12/2026
Hora actual: 13:25:24 (UTC)
C:\>datetime /TZ
Zona horaria: Europe/Madrid
Desfase UTC: +01:00
tzdata: 2026f
C:\>datetime
Fecha actual: 29/12/2026
Hora actual: 14:25:38
```

`datetime` is also shipped as `org.neodos/datetime` (`userbin/datetime/neopkg.toml`).
After installing the package, `neoshell` resolves `<PATH>/<cmd>/<cmd>.nxe`
before `<PATH>/<cmd>.nxe`, so the package copy runs side-by-side until the
next image rebuild.

NeoCfg includes a **Date and time** panel (`ClockModule`) that displays the
current IANA zone, UTC offset/DST, active tzdata version, and the `ntpd`
publication (`State`, `Server`, `LastSync`, `LastError`). Pressing Enter runs
`ntpd /ONCE` and reports success/failure; the **Time zone** panel remains the
zone selector.

## Maintaining tzdata

`packages/tzdata` is the single source for both the image baseline and the
update package:

1. Replace the TZif tree under `packages/tzdata/Zoneinfo/` with the new IANA
   release.
2. Update `Zoneinfo/zones.txt` (one IANA id per line) and
   `Zoneinfo/tzdata.version` (e.g. `2026g`), plus `AVAILABLE_ZONES` /
   `TZDATA_VERSION` in `libtimezone/src/source.rs` for the image baseline.
3. Bump the package version in `packages/tzdata/neopkg.toml` (for example
   tzdata `2026f` -> `2026.6.0`, `2026g` -> `2026.7.0`) and `release`.
4. Rebuild with `neodev build --image` (with the package signing key) to
   produce `tzdata.nxp` and the repository index, then publish it. Clients run
   `neoget /UPDATE` and `neoget /UPGRADE`.

## Kernel ABI

| Class | Name | Direction | Payload |
| --- | --- | --- | --- |
| `ObInfoClass::TimeZoneInfo = 64` | full state | query | `SysTimeZoneInfo` (84 bytes) |
| `ObSetInfoClass::TimeZone = 73` | set/validate/persist | set (admin) | `SysTimeZoneConfig` (84 bytes) |
| `ObInfoClass::TimeZone = 40` | legacy fixed config | query | `SysTimeZone` (16 bytes) |
| `ObInfoClass::LocalDateTime = 41` | kernel-derived local time | query | `SysDateTime` (7 bytes) |

No new syscall number or ObType is added; all access goes through
`sys_ob_query_info` / `sys_ob_set_info` on `\Global\Info\DateTime`.
See [`../design/timezone-local-time-design.md`](../design/timezone-local-time-design.md)
and [`../kernel/objects.md`](../kernel/objects.md).
