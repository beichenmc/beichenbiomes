# beichen-profiler: opt-in signal sampler & container safety

> **Production policy (updated 2026-12-04):**
> - The in-process Linux/glibc `SIGPROF` signal sampler is gated behind the opt-in
>   `signal-sampler` feature (`beichen-server`'s `signal-profiler` feature) and is
>   **disabled by default** in production builds. Always-on tick-phase timing
>   (`/tps phases`, `/profiler spikes`, `thread_cpu_ns`) remains active with zero
>   signal handlers; for production stack profiles use external `perf` / eBPF.
> - `StackReadMode::Direct` (in-place raw pointer dereference inside `sigprof_handler`)
>   has been **removed**. If `process_vm_readv` is refused by seccomp/LSM, sampling
>   fails closed rather than risking a live-server segfault.
> - The 4 KiB `process_vm_readv` read window is pre-allocated off the interrupted
>   thread's stack (per-ring / capture scratch).

## Historical container probe (checked 2026-11-23)

The sampler reads frame pointers exclusively through `process_vm_readv`. A session-start probe (`probe_remote_read`
in `src/sampler.rs`) copies 16 bytes of the process's own stack through that syscall. If the copy fails,
the session refuses to start. When allowed, the server logs:

- `profiler: stacks are read with process_vm_readv` (INFO): `RemoteVm`.

## Result

Both modes were run in a container (Fedora 44, kernel 7.1.5, podman 5.8.4, rootful). Each run
was a release `beichenmc` (`261cf99b5` plus the log line above), `/profiler start --timeout 30` over
RCON with a bot in the world, and the 30 s session timed out into `profiler/<id>/report.md`.

| Run | seccomp profile | `process_vm_readv` (raw syscall, zero iovecs) | Mode, from the log | Tick samples | Report |
|---|---|---|---|---|---|
| A | moby/profiles `default.json` as fetched | allowed (`0`) | `RemoteVm` (INFO) | 7476 | complete, Rust frames symbolized |
| B | the same file minus its `minKernel: 4.8` allow of `process_vm_readv`, `process_vm_writev` and `ptrace` | `EPERM` (`-1`) | `Direct` (WARN) | 7493 | complete, Rust frames symbolized |

At 4 ms over 30 s the tick thread gives about 7500 samples; both runs got 99.7% or more of that. Both
reports have the same `beichen_server::` frames in the call tree. The server stayed up through both
sessions, and no other `EPERM` appeared (no `perf_event_open`: the sampler uses SIGPROF timers and
`tgkill`, and `/proc/self/maps` reads succeed under both profiles).

Run B's profile is a synthetic profile. It keeps the default's `CAP_SYS_PTRACE`-gated rule and drops only the
kernel-4.8 allow, so it reproduces the refusal the fallback exists for.

## Premise check: Docker's default profile does not refuse `process_vm_readv` here

The 2026-11-20 audit reported `-EPERM` from `process_vm_readv` in the Pterodactyl containers. The default
profile does not reproduce that: the `default.json` on moby/profiles `main` (sha256
`3320527d4568265ac97a077609b1bfd4cfd0d789eeb9239b7e094b1526675406`, fetched 2026-11-23 from
`https://raw.githubusercontent.com/moby/profiles/main/seccomp/default.json`) allows
`process_vm_readv`, `process_vm_writev` and `ptrace` unconditionally on kernels 4.8 and later
(`minKernel`), and only gates them on `CAP_SYS_PTRACE` for older kernels. The Docker docs table
(https://docs.docker.com/engine/security/seccomp/) still says `process_vm_readv` is blocked "by dropping
`CAP_SYS_PTRACE`", which matches the rule for kernels before 4.8 only.

So on a modern host a stock Docker-default container should take the `RemoteVm` path. The probe and fallback
stay necessary for any profile that refuses the call. The EPERM from the audit must come from another filter:
a custom profile on the Wings node, an older kernel, or an LSM. Verify it on a production node with the same
check used here (a container with the production seccomp and capabilities):

    podman run --rm --security-opt seccomp=<profile.json> <image> \
      perl -e 'my $r = syscall(310, $$, 0, 0, 0, 0, 0); printf("%d %s\n", $r, $! ? "$!" : "ok")'

`0` means allowed; `-1 Operation not permitted` means the filter refuses it and the server takes `Direct`.
For the server itself, the log line at the first `/profiler start` gives the mode.

A Docker/Wings container host with kernel
`6.12.117+deb13-amd64`, Docker's builtin seccomp profile, AppArmor `docker-default`, `no-new-privileges`,
not privileged, no added capabilities (Wings drops ten, `CAP_SYS_PTRACE` is not in the default set): the
builtin profile allows the call on that kernel, and a read of the server's own memory skips the LSM
`ptrace` check (`__ptrace_may_access` returns early for the same thread group), so such hosts take
`RemoteVm`. The log line of the first `/profiler start` confirms the active mode.

## Procedure

Worktree: a clean checkout of the repository (e.g. `git worktree add -b profcontainer ../profcontainer main`).

1. Build: `cargo build --release -p beichen-server --bin beichenmc`. The binary links only glibc, libgcc_s and libm, so it runs in the
   yolks image as is (`ghcr.io/pterodactyl/yolks:java_25` is Ubuntu 26.04, glibc 2.43, the same glibc as the
   build host).
2. Run directory `<run>` (owned by uid 1001, the image's `container` user), with
   `profiles/` copied from the worktree, `beichenmc`, and:
   - `server.toml`: `profile = "vanilla"`, `profiles_dir = "profiles"`, `server_root = "."`, `[rcon] bind = "0.0.0.0"`.
     RCON's bind address is the BeichenMC-only `rcon.bind` key in `server.toml`, not a vanilla property.
   - `server.properties`: `server-port=25565`, `server-ip=0.0.0.0`, `online-mode=false`, `enable-rcon=true`,
     `rcon.port=25575`, `rcon.password=<random, kept in a 0600 file>`, `level-name=world`, `view-distance=6`.
3. Container, `run-container.sh` (Wings-like: no `--privileged`, no `--cap-add`, podman's default capability
   set, which on this host is `CapBnd 0x800405fb`: CHOWN, DAC_OVERRIDE, FOWNER, FSETID, KILL, SETGID, SETUID,
   SETPCAP, NET_BIND_SERVICE, SYS_CHROOT, SETFCAP; no `CAP_SYS_PTRACE`):

       podman run -d --name pc --security-opt seccomp=<profile.json> --memory 6g \
         -p 127.0.0.1:25640:25565 -p 127.0.0.1:25740:25575 \
         -v <run>:/home/container:Z -w /home/container \
         ghcr.io/pterodactyl/yolks:java_25 ./beichenmc server.toml

   Game and RCON are published only on loopback ports (25640 game, 25740 RCON).
4. Load: a bot joins with `tools/bots/lib/harness` on the 26.3 stack (`BEICHEN_BOT_PROTOCOL=26.3`, the server is
   protocol 777). It stays in the world (or walks forward for 40 s).
5. `profiler start --timeout 30` over RCON (`rcon.port`). The session writes
   `profiler/<id>/{profile.json,profile.html,report.md}` and `profiler/latest.*`.
6. Check: `grep 'stacks are read' server.log` (or `refused`), `report.md` has the `## Threads` table with the
   tick thread's sample count (about 7500 for 30 s at 4 ms), the phase table and symbolized `beichen_server::`
   frames, and the server log shows no panic.

## Known limits (not fixed here)

- The top "finding" in every report is `libc.so.6+0x…` at 97% self time. That is the tick thread's idle
  `nanosleep` inside `pace_loop` (`std::thread::sleep`, 96.5% of the tick thread's total). The stripped libc
  has no symbol for that internal address, so it stays unsymbolized: a libc debug file would fix it, not a
  change in the sampler. Read the report's phase table for the real tick cost.
- A fresh world in this build has air at the spawn column. `execute if block -24 y 8 minecraft:stone` fails for
  y from 63 down to -60, and the air also appears at (0,63,0), (100,63,100) and (-200,63,150). A bot standing at
  spawn falls below the world (y=-60 and -126 in the two runs). It is not a profiler issue; the profiler ran
  fine over that world. Worldgen should check the surface generation; the cause is not investigated here.
