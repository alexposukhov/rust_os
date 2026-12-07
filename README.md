# RustOS - minimal x86_64 kernel for QEMU

A freestanding kernel written from scratch in Rust. **No external crates**:
only `core` and `alloc` from the Rust sysroot.

## Requirements

* Rust toolchain (stable) with the bare-metal target and LLVM tools:
  ```
  rustup target add x86_64-unknown-none
  rustup component add llvm-tools
  ```
* `qemu-system-x86_64` to run it (not a build dependency).

## Build

```
./build.sh
```
Which is equivalent to:
```
cargo build --release
rust-objcopy -O elf32-i386 target/x86_64-unknown-none/release/rustos build/kernel32.elf
```
(`rust-objcopy` lives in `$(rustc --print sysroot)/lib/rustlib/<host>/bin/`; GNU
`objcopy` works too.) The conversion is needed because QEMU's `-kernel` loader
only accepts 32-bit Multiboot ELF images; the kernel's entry stub is 32-bit
code that switches to long mode itself.

## Version (`/etc/os-release`)

`build.rs` reads git at build time and the kernel writes `/etc/os-release` at boot
(`cat /etc/os-release`, also shown by `uname` and the boot banner):

| Git state | VERSION_ID |
|-----------|------------|
| HEAD is exactly on the latest tag | `BRANCH_TAG`, e.g. `main_v1.2.0` |
| commits on top of the latest tag | `BRANCH_TAG_HASH`, e.g. `main_v1.2.0_3fa9c1e` |
| no tag in the repository | `BRANCH_notag_HASH` |
| not a git checkout / no `git` | `unknown` |

Characters other than letters, digits, `.` and `-` in branch/tag names become `-`.
The version is refreshed whenever HEAD, the tags or `build.rs` change. Uncommitted edits do
not change it.

## Run

```
./run.sh
```
Which is equivalent to:
```
qemu-system-x86_64 -kernel build/kernel32.elf -m 128M -vga std -serial stdio -no-reboot
```
You can type in the QEMU window (PS/2 keyboard) or in the launching terminal
(serial). Headless: add `-display none` (the `gui` command then reports no framebuffer
only if `-vga std` is missing).

You should reach the prompt `/ # ` after the boot log.

## Shell

Builtins: `help echo pwd cd ls tree cat mkdir rmdir rm touch chmod cp mv head tail wc grep
sort seq ps spawn kill sleep free uptime uname env export clear gui true false shutdown reboot`
(`halt` and `poweroff` are aliases of `shutdown`; `shutdown -r` reboots).

Syntax: pipes `a | b`, redirection `> >> <`, sequencing `a; b`, variables
`X=1`, `$X`, `${X}`, `$?`, quotes `'...'` and `"..."`.

```
/ # echo hello > /tmp/a
/ # seq 5 | sort -r | head -n 2
/ # cat /tmp/a | grep -i HEL
/ # spawn 3        # background kernel task, see it in `ps`
/ # gui            # desktop; drag windows with the mouse, Esc/Q to leave
```

`tree [-d] [-L N] [DIR...]` draws a directory tree (`-d` directories only, `-L N` limits depth)
and ends with a count of directories and files. Mounted filesystems appear in place.

## GUI display and mouse

* **Resolution:** `gui` defaults to 1280x720 (fits a normal host window). Choose another with
  `gui WIDTH HEIGHT`, e.g. `gui 1920 1080` for a fullscreen QEMU on a big monitor
  (`FULLSCREEN=1 ./run.sh` starts QEMU fullscreen). The size must be at least 640x480.
* **Layout:** window sizes and positions are computed from the actual screen size, and windows
  can never be dragged (or opened) partly off screen, so title bars and close buttons stay reachable.
* **Mouse:** the GUI switches QEMU's `vmmouse` to **absolute** mode (`run.sh` passes
  `-machine vmport=on`). The host cursor position over the QEMU window is then the pointer
  position: no click-to-grab, no Ctrl+Alt+G, edges and scaled/fullscreen windows work. The
  `gui` log line says `pointer absolute (vmmouse)`. If that is not available it falls back to
  relative PS/2 (click inside the window to grab the mouse; Ctrl+Alt+G releases it).

## GUI file navigator

`gui` opens a **FILES** window on `/`. Click a row to select it; double-click a folder
(or press Enter / Right) to enter it; the `UP` button, Backspace or Left go to the parent.
Up/Down/PgUp/PgDn/Home/End move the selection (keyboard goes to the window on top - click it
first). The status bar shows mode and size of the selection; folders without the owner read
bit report `PERMISSION DENIED`. Mounted filesystems such as `/proc` can be browsed too.
The built-in font only has A-Z, 0-9, `- . : / _`, so other characters in names appear blank.
There is no mouse-wheel/scrollbar yet; use the keys for long lists.

## GUI web browser

In `gui`, the taskbar has **FILES**, **WEB** and **EXIT** buttons (the red square on a window
closes it; WEB/FILES open it again). The browser has BACK, an address bar and GO.

* Click the address bar (or press `g`), type a URL (`example.com` means `http://example.com`),
  press Enter. While the bar is focused every key is typed, including `q` and Esc (Esc cancels);
  click the page to unfocus.
* Click links to follow them. Up/Down/PgUp/PgDn/Home/End or the right-hand scrollbar scroll;
  Backspace or BACK goes back. The status bar shows the HTTP status, size and page title.
* It renders HTML text: headings, paragraphs, lists, tables as `|` separated cells, `<pre>`,
  links (blue, underlined), image alt text, form fields as `[_____]`. No CSS, images or JavaScript;
  forms cannot be submitted. Text is drawn in capitals (the built-in 5x7 font has no lower case).
* Loading blocks the desktop (the cursor freezes) until the server answers or times out.
* **HTTPS works** (`https://example.com`, `https://www.google.com`, redirects to https are
  followed), with the limits listed under "HTTP (`curl`)": TLS 1.2 only and the server
  certificate is **not verified**, so do not type passwords. Plain-HTTP sites and a server on
  the host (`python3 -m http.server 8000`, open `http://10.0.2.2:8000/`) work too.

## Mounting (`mount`, `umount`)

There are no disks yet, so mountable filesystems live in RAM:

| Type | What it is |
|------|------------|
| `tmpfs`, `ramfs` | a fresh, empty, writable tree |
| `9p` | a host folder shared by QEMU over virtio-9p (see below) |
| `proc` | read-only virtual files computed on every read: `uptime`, `meminfo`, `version`, `mounts`, `tasks` |

`/proc` is mounted at boot; `/mnt` is an empty directory for experiments.

```
/ # mount                                  # list mounts
/ # mount -t tmpfs scratch /mnt            # new empty filesystem on /mnt
/ # echo hi > /mnt/a ; ls /mnt
/ # mount -o remount,ro /mnt              # make it read-only (rw to undo)
/ # echo x > /mnt/b                        # -> Read-only file system
/ # umount /mnt                            # contents are discarded
/ # cat /proc/meminfo ; cat /proc/mounts
```
`mount -t TYPE DIR` also works (the type doubles as the source name). Mounting hides what
was in the directory before, and mounts can be stacked (unmount the top one first).
`umount` refuses while the shell is inside the mount or another mount is below it, and
`rm`/`mv` refuse to touch a mount point (`Device or resource busy`). Not supported: bind
mounts, mount options other than `ro`/`rw`/`remount`, and persistence (RAM only).

### Host folder (9p)

`run.sh` shares `./share` (or `SHARE=/path ./run.sh`; `NO9P=1` disables it) with the
guest as a virtio-9p device tagged `hostshare`:

```
/ # mount -t 9p hostshare /mnt     # or: mount -t 9p /mnt
/ # ls /mnt ; cat /mnt/notes.txt
/ # echo hi > /mnt/from-guest.txt  # appears in ./share on the host
/ # mkdir /mnt/d ; mv /mnt/a /mnt/d ; rm -r /mnt/d ; umount /mnt
```
The equivalent QEMU options are
`-fsdev local,id=hostshare,path=DIR,security_model=none -device virtio-9p-pci,fsdev=hostshare,mount_tag=hostshare,disable-modern=on`
(`disable-modern=on` selects the legacy I/O-port virtio interface the driver uses).

How it works: `src/drivers/virtio.rs` (polled legacy virtio transport) and
`src/drivers/ninep.rs` (9P2000.L client) talk to QEMU; `src/fs/hostmount.rs` ties it into
the filesystem. The directory tree (names, modes, sizes) is scanned when you mount - up to
4096 entries, 12 levels deep, symlinks and special files skipped. File contents are read
from the host on every access; writes, `touch`, `mkdir`, `rm`, `mv` go to the host first.
Limits: names added/removed on the host later need `umount` + `mount`; files over 8 MiB
are refused; `mv` works only inside the same share (`cp` works across filesystems);
`chmod` on a share changes only the in-guest view; permissions follow the host user running QEMU.

## Networking (`ifconfig`, `ping`)

`run.sh` attaches a legacy virtio-net card on QEMU user-mode networking (`NONET=1` disables
it): `-netdev user,id=net0 -device virtio-net-pci,netdev=net0,disable-modern=on`. The boot
log prints `net: eth0 <mac> 10.0.2.15`. Defaults match QEMU's built-in network: address
10.0.2.15/24, gateway 10.0.2.2 (the host as seen by the guest), DNS server 10.0.2.3.

```
/ # ifconfig                       # show address, mask, gateway, MAC
/ # ping 10.0.2.2                  # the gateway (4 pings; -c N, Ctrl-C stops)
/ # ping 10.0.2.3
/ # ifconfig eth0 10.0.2.20 255.255.255.0 10.0.2.2   # change settings
```
### HTTP (`curl`)

```
/ # curl http://10.0.2.2:8000/                        # GET from the host
/ # curl -i http://example.com/                       # include response headers
/ # curl -d 'name=rust&v=1' http://10.0.2.2:8000/     # POST (form encoded)
/ # curl -X POST -H 'Content-Type: application/json' -d '{"a":1}' http://10.0.2.2:8000/api
/ # curl -d @/tmp/body.txt http://10.0.2.2:8000/      # POST the contents of a file
/ # curl -o /tmp/page.html http://example.com/        # save the body to a file
```
Options: `-X METHOD`, `-d DATA|@FILE` (implies POST), `-H 'Name: value'` (repeatable), `-i`, `-o FILE`.
The host as seen from the guest is `10.0.2.2`, so `python3 -m http.server 8000` on the
host serves GETs, and `nc -l 8000` on the host prints a raw POST. Host names are resolved
through QEMU's DNS (10.0.2.3). `https://` is supported through a from-scratch TLS 1.2
client (`src/net/tls.rs`, primitives in `src/net/crypto/`: SHA-256/HMAC, AES-128-GCM, X25519).
It offers only `ECDHE_{RSA,ECDSA}_WITH_AES_128_GCM_SHA256`, so servers that require TLS 1.3
only, or other ciphers, fail with a TLS error. **Security limits: the server certificate and
key-exchange signature are not verified (no X.509/RSA/ECDSA, no CA store), so an active
man-in-the-middle is not detected; under QEMU's default CPU (no RDRAND) random numbers come
from the TSC/timer, which is weaker than a real entropy source.** The client speaks HTTP/1.0 with `Connection: close`,
follows no redirects, and stops at 4 MiB. Underneath: `src/net/` has UDP, a DNS resolver
(`dns.rs`), a blocking stop-and-wait TCP client (`tcp.rs`), TLS (`tls.rs`) and the HTTP client (`http.rs`).

Layers: `src/drivers/virtio.rs` (shared transport) and `virtionet.rs` (NIC) -> `src/net/`
(Ethernet, ARP, IPv4, ICMP echo). Frames are received by polling while a command waits, so
there is no background reception and ping times have 10 ms granularity. Not implemented:
a TCP server, DHCP, TLS 1.3 / certificate verification, IPv6, IP fragmentation (`ping` takes only dotted addresses; `curl` resolves names).
SLIRP does not forward ICMP to the real internet in every setup, so pinging external
addresses may time out even though 10.0.2.2/10.0.2.3 answer.

## Midterm Commander (`mc`)

`mc` opens a two-panel file manager (like Midnight Commander). The left panel starts
in the shell's current directory, the right one in `/tmp`. The panel with the
highlighted cursor is active; copy and move go from the active panel to the other one.

| Key | Action |
|-----|--------|
| Up / Down / PgUp / PgDn / Home / End | move the cursor |
| Enter | open a directory (or view a file); `/..` goes up |
| Backspace | go to the parent directory |
| Tab, Left / Right | switch the active panel |
| F3 or `v` | view the file (read-only; Up/Down/PgUp/PgDn/Home/End, Left/Right, `q`/Esc to close) |
| F5 or `c` | copy the file or directory (recursively) to the other panel, with confirmation |
| F6 or `m` | move it there, with confirmation |
| F10 or `q` | quit back to the shell |

Copy and move honour `chmod` permissions (a copy keeps the source's mode). Editing from
inside `mc` is not implemented yet - use `vi`. F-keys work from the QEMU window and over
serial (terminal F-keys), and the letter keys always work.

## Scripting (`rush`, the Rust shell)

`rush` is a bash-like interpreter built into the kernel. `/bin/rush` and `/bin/rsh`
exist as entries in the ramfs and map to it. A script is run directly when **all** of
these hold: the file ends in `.rsh`, its first line starts with `#!/bin/rsh`
(`#!/bin/rush` also works), and it has the execute bit (`chmod +x`).

```
/ # cd /home
/home # ./demo.rsh Alice            # a ready-made example script
/home # vi hello.rsh                # write your own, then:
/home # chmod +x hello.rsh
/home # ./hello.rsh one two         # or:  rush hello.rsh one two
/home # rush -c 'for i in 1 2 3; do echo $i; done'
```

Example script:
```sh
#!/bin/rsh
name=${1:-world}
square() { echo $(($1 * $1)); }
for n in 1 2 3; do
    if [ $n -ne 2 ]; then echo "$name: $n squared is $(square $n)"; fi
done
```

Supported: comments, variables, `$1..$9 $# $@ $* $?`, `${V:-default}`, `${#V}`,
`$(cmd)`, `$((expr))` (`+ - * / %`, comparisons, `&& || !`), pipes and redirection,
`;`, `&&`, `||`, `!`, `if/elif/else/fi`, `while/until/for ... do ... done`,
functions (`name() { ... }`, `local`, `return`), `break/continue`, `exit`,
`test`/`[ ]` (`-e -f -d -r -w -x -s -z -n`, `= != -eq -ne -lt -le -gt -ge`),
`read [-p prompt] VAR`, `printf`, `shift`, `source`, `unset`, `echo -e`.
The same interpreter handles the interactive prompt, so one-line loops work there too.
Ctrl-C stops a running loop.

Not supported: `case`, here-documents, arrays, redirection on `done`/`fi`/`}`,
quoted strings spanning several lines, background jobs (`&`).

## Permissions (`chmod`)

Every file/directory has rwx bits shown by `ls -l`. Files default to `rw-r--r--`,
directories to `rwxr-xr-x`. There is a single user who owns everything, so only the
**owner** bits are enforced: no `r` blocks reading (`cat`, `cp` source, `vi`), no `w`
blocks writing (`>`, `vi :w`), on a directory `w` is needed to create/remove/rename
entries, `r` to list it and `x` to `cd` into it.

```
/ # chmod 444 /home/readme.txt        # octal
/ # echo x >> /home/readme.txt        # -> Permission denied
/ # chmod u+w /home/readme.txt        # symbolic: [ugoa][+-=][rwxX], comma separated
/ # chmod -R go-w /home                # recursive
/ # ls -l /home
```

## Editor (`vi` / `vim`)

`vi [file]` opens a vi-style modal editor (works in the QEMU window and over serial).

| Mode | Keys |
|------|------|
| Normal | `h j k l` / arrows, `0 $ ^`, `w b`, `gg G` (`12G` goes to line 12), `x`, `dd`, `D`, `yy`, `p P` (line-wise), `J`, `r<char>`, `u`, `o O`, `i a I A`, `/text`, `n N`, `ZZ`; counts work (`3dd`, `5j`) |
| Insert | type text, Enter, Backspace, Delete, Tab (4 spaces), arrows, `Esc` to leave |
| Command (`:`) | `:w [file]`, `:q`, `:q!`, `:wq`, `:x`, `:NUMBER` |

Files live in the ramfs, so they are lost on reboot. Example:
```
/ # vi /tmp/hello.txt        # press i, type, Esc, then :wq
/ # cat /tmp/hello.txt
```

## Layout

```
linker.ld                 kernel at 1 MiB
src/boot/                 Multiboot v1+v2 headers, 32->64-bit switch, identity paging
src/memory/               pmm (bitmap), vmm (page tables), heap (free list), memory map
src/interrupts/           IDT + asm stubs, 8259 PIC, PIT timer
src/drivers/              serial, vga text, ps2 keyboard+mouse, pci, bga framebuffer, console
src/process/              tasks + cooperative context switch
src/fs/                   in-memory filesystem
src/shell/                parser + builtin utilities
src/tui/                  shared full-screen helpers (frame diffing, key decoding)
src/editor/               vi-style text editor
src/commander/            two-panel file manager (mc)
src/rush/                 script interpreter (control flow, functions, arithmetic)
src/ui/                   desktop skeleton (windows, taskbar, cursor)
```

## Design notes

* **Boot**: both Multiboot headers share one 32-bit entry; QEMU uses v1, GRUB2 v2.
  First 4 GiB identity-mapped with 2 MiB pages (covers RAM and the PCI framebuffer).
* **Memory**: bitmap frame allocator over the first 1 GiB, 4-level page-table
  walker that splits 2 MiB pages on demand, 8 MiB heap taken from contiguous frames.
* **Interrupts**: PIC remapped to vectors 32-47; hand-written asm stubs build a
  `TrapFrame`. Exceptions print state and halt. APIC is not implemented.
* **Tasks**: ring-0 threads, cooperative round-robin (`yieldNow`). Waiting for
  input or sleeping yields automatically. No preemption yet.
* **Graphics**: Bochs VGA (`-vga std`) via port 0x1CE/0x1CF; framebuffer address
  from PCI BAR0. The `gui` command is the "switch on" point.
* **unsafe**: every `unsafe` block carries a `SAFETY` comment.

## Known limitations

* Pipelines buffer each stage's output (no streaming); `cat` with no input does not read the console.
* Ramfs only: nothing persists across reboot.
* If linking complains about duplicate `memcpy`/`memset`, delete `src/runtime.rs`
  and its `mod runtime;` line (the sysroot's compiler-builtins then provides them).
