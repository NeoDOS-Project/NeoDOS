# SMP1 network probes: Ring-0 kernel-worker starvation and guard drop order

**Branch:** `fix/smp1-network` (based on `develop` @ `d1a55f0`, includes #1149).
**Symptom:** on one vCPU, `tcptest`, `netcli`, `netsrv` and the `ASYNCTEST`
boot probe failed; DHCP, DNS/NTP and loopback ICMP worked. On 2/4 vCPUs the
same probes could also fail when work stealing moved a Ring-3 service onto an
AP whose syscall-return path had a Ring-3 fallback ready.

---

## Reproduction

Direct QEMU/KVM, same `disk_image.img`, serial captured to a private file:

```bash
/tmp/opencode/net1_direct_qemu.sh /tmp/.../serial.log 1   # also smp=2/4
# image built with: neodev build --quick --image --enable-tests \
#   --enable-network-test
```

`neodev test --kvm --config /tmp/opencode/neodev_qemu_smp1.toml --timeout 400`
reported `OVERALL: PASSED` even with the failing probes because its Shell
check only observes that NeoShell starts; the serial probe output must be
checked explicitly.

### Before (SMP1)

```text
[AIO] start
[AIO] FAIL write-completion
[CMDTEST] PING PASS                  # loopback ICMP: synchronous, no tcp_tick
[dhcpd] OFFER / ACK ...              # UDP + ARP through sys_yield polling
[ntpd] sincronizado: offset=...      # UDP/DNS through sys_yield polling
[tcptest] el contenido c2s no coincide
[tcptest] FAIL
[netcli] selftest retry (x3)
[netcli] FAIL
[netsrv] FAIL
[neoinit] test completed: ASYNCTEST
```

The same failures reproduced on SMP2 direct (`[AIO] FAIL write-completion`,
`tcptest`/`netcli`/`netsrv` FAIL): userland services can be stolen onto an AP,
so the AP syscall-return path also had a Ready Ring-3 fallback.

### Root cause 1 — syscall-return veto of Ring-0 kernel workers

`syscall_try_resched` (`neodos-kernel/src/syscall/resched.rs`) rejected a
non-Ring-3 `next` whenever `select_fallback_ring3` found any Ready Ring-3
thread. On SMP1 the residency services (`dhcpd`, `netd`, …) call `sys_yield`
continuously, so every syscall return picked Ring-3 again; `netpump` was only
rescued by the 5000-tick #355 hand-off/aging path. Consequently `tcp_tick()`
(only run from `net_tick()` on `netpump`) never flushed buffered TCP payloads
(`send_all` only fills `send_buf`) and never drove SYN/FIN/RTO timers;
`asyncio` never completed the AIO write request either. `sys_yield` only calls
`network_poll_all()` (RX/loopback), not `tcp_tick()`.

### Root cause 2 — lock unlocked after preemption/interrupts were restored

Enabling kernel workers to run exposed a second latent defect: the `Drop` impls
of `PreemptMutexGuard` and `IrqMutexGuard` called `preempt_enable()` /
`lower_irql()` (which restores IF) **before** the inner `spin::MutexGuard`
field was dropped. During that window the lock was still held while
`preempt_disabled()` was false (or interrupts were enabled). A timer tick with
`yield_requested` set could switch a kernel worker out mid-unlock, leaving the
lock locked forever. GDB on the hung SMP1 VM showed the CPU spinning in
`kwait::arm_waiter_deadline` on `WAIT_DEADLINES` (`lock=1`) with a kernel worker
(`netpump`/`writeback`) scheduled meanwhile. `PreemptMutex` protects
`TCP`/`SOCKET_MANAGER`/`WAIT_DEADLINES`/`FLUSH_LOCK`; the same ordering hazard
applied to IRQ-reachable `IrqMutex` locks (INV-3 / Rule 3.5.1).

---

## Fix

- `scheduler/schedule.rs`: added `ReschedNonRing3` and
  `resched_non_ring3_action`. The syscall-return path accepts a genuine
  non-idle Ring-0 kernel worker even when a Ring-3 fallback is Ready; only
  idle-without-handoff and user threads with transient Ring-0 frames revert.
- `syscall/resched.rs`: use `resched_non_ring3_action` for the non-Ring-3
  decision and reuse its fallback result instead of a second scan.
- `scheduler/mod.rs`: `PreemptMutexGuard` releases the spin lock before
  `preempt_enable()`.
- `hal/x64/irql.rs`: `IrqMutexGuard` releases the spin lock before
  `lower_irql()`.

The worker runs one turn, calls `yield_current_thread()` (switch-out at the
next timer tick, preserving the #338/Phase 13-A live-frame rule) and is
re-enqueued behind Ready Ring-3 threads, so Ring-3 progress is preserved. No
priority boost, sleep, or probe timeout was changed.

## Regression test

`n1149_resched_accepts_kernel_worker_before_ring3_fallback` in
`scheduler/tests/regressions.rs` asserts that a genuine kernel worker is
dispatched despite a Ring-3 fallback, that a user thread with a Ring-0 frame is
still rejected, and that idle still requires the #355 hand-off.

## Validation

| Run | Result |
| --- | --- |
| Direct QEMU/KVM SMP1 (after) | AIO PASS, tcptest PASS, netcli PASS, netsrv PASS, DHCPTEST PASS, NTP synced, ping-lo PASS |
| Direct QEMU/KVM SMP2 (after) | AIO PASS, tcptest PASS, netcli PASS, netsrv PASS, DHCPTEST PASS, NTP synced, ping-lo PASS |
| Direct QEMU/KVM SMP4 (after) | AIO PASS, tcptest PASS, netcli PASS, netsrv PASS, DHCPTEST PASS, NTP synced, ping-lo PASS |
| `neodev test --kvm` SMP1/SMP2/SMP4 | PASS: 1464 kernel tests + Command + Shell each (37.2s / 77.9s / 55.0s) |

Before runs: SMP1 and SMP2 direct both failed AIO/tcptest/netcli/netsrv.
After runs: `IRETQ_AUDIT bad=0`, `READY_GUARD rejected=4` (cross-CPU
ownership deferrals only), zero `[K355]`, zero `SCHED_WARN`; all four network
probes and `ASYNCTEST` passed on 1, 2 and 4 vCPUs without retries.

Unrelated pre-existing probe notes (unchanged before/after): `PACKTEST` reports
`[PACK] FAIL install write` on baseline; direct SMP4 runs that reuse a mutated
disk image also report state-dependent `FILE`/`STORAGE`/`WAITTEST` failures.
Network probes and `ASYNCTEST` are green across 1/2/4 vCPUs.
