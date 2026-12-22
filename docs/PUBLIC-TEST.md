# The public test, part 1: exposing the server and watching it

**Decision (owner, fill in before the first run): A (quick tunnel, no domain) / B (named tunnel,
own domain on a free Cloudflare account).** Date: ____ . Both are ready; the choice only decides which
of the two sections below you follow.

This runbook puts the server that runs in the reference virtual machine (`docs/DEPLOYMENT.md`) on
the public Internet for a short, deliberate test, and shows how to watch it live with `btop` while
simulated users use it. The load test itself is #92; this part is the exposure and the watching.

Every step says: the exact command, what it changes, how big a download it is, how to undo it, and
what you should see. Nothing in this document was run while it was written: the scripts were
checked with `bash -n`, `shellcheck` and `D2_DRY_RUN=1` only. Facts about Cloudflare, `cloudflared`
and `btop` carry their source; the web pages were read on 2026-12-22.

## How it works, in three sentences (for the defence)

The laptop cannot be reached from the Internet (it sits behind a home router or a phone hotspot), so
a small program on it, `cloudflared`, opens **outgoing** connections to Cloudflare, which gives the
site a public HTTPS address and sends each request back through those connections. HTTPS ends at
Cloudflare, so the server sees plain HTTP from `10.77.0.1` (the laptop) and learns the visitor's real
address only from a header, which it may believe only because the sender is our own tunnel. The
tunnel forwards to exactly one address, `http://10.77.0.2:8080`, has a time limit and three ways to
stop it, and the guard rules of `deploy/vm/guard.nft` keep the guest from opening any connection to
the laptop.

```
visitor --HTTPS--> Cloudflare <==outgoing connections== cloudflared (laptop) --HTTP--> 10.77.0.2:8080 (guest)
```

`cloudflared` runs on the **laptop**, not in the guest: the guest has no Internet access by design,
and the tunnel's CPU and memory then do not count against the one vCPU being measured. SSH (port
22 of the guest) and everything else on the laptop are not forwarded and cannot be reached from
outside.

## A or B

| | A. No domain: quick tunnel | B. Own domain on a free Cloudflare account: named tunnel |
|---|---|---|
| Command | `deploy/tunnel.sh quick [minutes]` | `deploy/tunnel.sh named [minutes]` |
| Account | none: "You do not need a Cloudflare account or domain" [1] | free Cloudflare account; the domain's name servers moved to Cloudflare [3] |
| Address | random `https://<words>.trycloudflare.com`, new on every start | `https://marathon.<your domain>`, the same every time |
| Limits | "Each Quick Tunnel supports up to 200 in-flight requests. Additional requests return a `429` response"; "no uptime guarantee"; "for testing and development"; no Server-Sent Events (the site does not use them) [1] | the normal free plan |
| CDN cache for the page and the state | not possible: HTML and JSON are not cached by default [6] and no rules can be set on a domain that is not yours | possible: 10 Cache Rules on the free plan [7] |
| Cost | nothing | the domain, typically a few euros a year |

**Recommendation: B if a domain is available**, because only a zone of your own can show target
design decision 6 of `docs/PLANNING.md` ("caches may answer for us"). Without a domain, A is enough
for a public demonstration and a smoke test; the number that describes the server comes from the
local measurement (#90) anyway.

## Before you expose anything

Tick every line, or do not start.

- [ ] **Synthetic data only.** The citizens file in the guest is the generated one (`data/`), the
      journal holds only test registrations. Tell everyone who tries the site to use the test
      identities you give them and never their own JMBG or e-mail address: a public form accepts
      whatever is typed. After the test the journal is deleted (section "After the test").
- [ ] **Protection.** Read the next section and decide.
- [ ] **The guard rules are loaded:** `sudo nft list table inet d2guard` shows the table with its
      four rules (it is loaded by `deploy/vm.sh net-up`; a reboot removes it).
- [ ] **Watching is ready:** `btop` on the laptop, and in the guest if you want it (section
      "Watching it").
- [ ] **A time limit is chosen:** 5 minutes for the first try, at most 120.
- [ ] **You know the three ways to stop** (section "Stopping").

### What protects the server today, and what does not

The `abuse-protection` topic is not finished. As of 2026-12-22:

| Protection | State | What it means for a public test |
|---|---|---|
| The client's identity behind the tunnel (#59, `TRUSTED_PROXY`) | **merged** (`src/client.rs`); off until you set it, see below | while it is unset every public visitor is `10.77.0.1` to the server and **all of them share one set of rate-limit buckets**: the first busy minute refuses everybody with `429`. Set it before the test |
| Rate limits per client and endpoint, answer `429` (#61) | **merged**, on by default (`src/limit.rs`, `docs/HTTP.md` "Rate limits"); `LIMITS=off` must not be in `deploy/guest/env` | one visitor gets at most 20 answers a second (240 in a burst), 40 writes then one every 4 s, 20 log-ins or sign-ups then one every 10 s, and a wrong guess costs four times as much; the whole server accepts at most 210 changes in a burst, then one every 5 s, however many visitors send them. The guest has one loop, so the read limit is exact there. Refusals are counted on the server's standard error, once a second (`journalctl -u d2`) |
| Cap on open connections per client (#62); the total is the event loop's table | **merged**, on with the rate limits (`src/limit.rs` `Gate`, `docs/HTTP.md` "Open connections per client") | a peer that reaches the server directly holds at most 64 connections; one more is closed at once. The tunnel's address (`TRUSTED_PROXY`) is exempt, because every visitor arrives from it: through the tunnel one visitor holds at most what the tunnel carries (200 requests in flight [1]), and its edge forwards only complete requests. The total is the table of 16,384 places, where the oldest connection without a request makes room first |
| What already holds | merged | event loops (one per vCPU, so one on the guest) with two helper threads for the requests that wait for the disk or a password hash, up to 16,384 connections at once, a 5 s deadline to receive a whole request (closed between 5 and 6 s), at most 4,096 B of request head and 2,048 B of body, one request per connection (`docs/HTTP.md`); the guest has 1 vCPU and 1 GB, so the laptop itself is not at risk; a quick tunnel carries at most 200 requests in flight and answers `429` beyond that [1] |

**#59, #61 and #62 are merged**: the protections a test with visitors you do not control waited
for are in. Keep the first test short all the same, watch `btop`, and stop
the tunnel at the first sign of traffic you did not expect. The worst realistic outcome is that the
site becomes slow or unavailable for the length of the test, and that junk registrations land in
the journal, which is deleted afterwards.

Switch the trust on before the test: in `deploy/guest/env` uncomment
`TRUSTED_PROXY=10.77.0.1`, then `deploy/deploy.sh` (it installs the changed settings and restarts
the service). `deploy/tunnel.sh` prints a warning while it is not set. Undo: comment it out again and
deploy. Set it only while the guest is reachable solely through the tunnel; the guard rules ensure
nothing else on the laptop's side can connect from `10.77.0.1`.

## One-time setup on the laptop

### 1. Install `cloudflared`

```
sudo pacman -S --needed cloudflared
```

- **Changes:** installs two files, `/usr/bin/cloudflared` and its manual page, nothing else: no
  service, nothing that starts by itself [9]. snapper takes its usual pre and post snapshots.
- **Size:** 7.93 MiB download, 26.86 MiB installed; depends only on `glibc` (`pacman -Si cloudflared`
  on 2026-12-22: version 2026.12.2-1 in `extra`, 2026.12.2-1.1 in `cachyos-extra-v3`).
- **You should see:** the usual pacman transaction with one package; then `cloudflared --version`
  names version 2026.12.2.
- **If the download fails with 404** (as happened with `strace` and `perf`: the local package list
  is older than the mirrors), do not run `pacman -Sy cloudflared`, which would update the list
  without the system (a partial upgrade). Install the same version from the Arch archive instead; pacman
  still checks its signature:

  ```
  sudo pacman -U https://archive.archlinux.org/packages/c/cloudflared/cloudflared-2026.12.2-1-x86_64.pkg.tar.zst
  ```

  (The file was there on 2026-12-22, 8,315,119 bytes.)
- **Undo:** `sudo pacman -Rns cloudflared`.

### 2. `btop` on the laptop

Already installed (`btop` 1.4.7, 1.7 MiB). Nothing to do.

### 3. `btop` in the guest (optional, for the second way of watching)

The guest has no Internet access by design, so it cannot download packages itself. The laptop
downloads Debian 13's own `btop` package once, checks it against the SHA-256 that Debian publishes,
and pushes it over SSH, the same way `deploy/deploy.sh` pushes the server:

```
deploy/btop.sh fetch      # on the laptop: download and verify
deploy/btop.sh install    # into the running guest: scp, then sudo dpkg --install
```

- **What it is:** `btop_1.3.2-0.1_amd64.deb`, the package of Debian 13 "trixie", SHA-256
  `8a36a753…cb9f18b626` [11]. It needs `libc6`, `libgcc-s1` and `libstdc++6` [12], which the pinned
  guest image already has (2.41, 14.2.0, 14.2.0 in the image's package list [13]).
- **Size:** 522.6 kB download, kept in `~/.local/share/d2-vm/base/` (`deploy/vm.sh destroy` keeps it,
  like the image); 1,609 kB installed in the guest [12].
- **Cost in the guest:** disk only, until someone runs it. While it runs it takes part of the one
  vCPU to draw its screen (every 2 s by default; `btop -u 4000` halves that) and a little SSH
  traffic. Do not keep it open during a measured run (#90).
- **You should see:** `fetch`: curl's progress, then `…btop_1.3.2-0.1_amd64.deb: OK`. `install`:
  dpkg's `Setting up btop (1.3.2-0.1) ...`, then btop's version line with 1.3.2.
- **Undo:** `deploy/btop.sh remove` (dpkg removes it from the guest); `rm ~/.local/share/d2-vm/base/btop_*.deb`
  on the laptop. A new guest (`destroy`, `create`) never has it.
- If Debian replaces the package in a point release, the pinned file leaves `deb.debian.org`; it
  stays on `https://snapshot.debian.org/package/btop/1.3.2-0.1/`, and
  `D2_BTOP_URL=<that file's URL> deploy/btop.sh fetch` uses it with the same SHA-256 check.

## Every time: bring the server up

```
deploy/vm.sh net-up          # only after a reboot: the tap device and the guard rules
deploy/vm.sh start
deploy/vm.sh wait
./scripts/dev.sh build && deploy/deploy.sh     # if the guest does not have the build you want
curl -s -o /dev/null -w '%{http_code}\n' http://10.77.0.2:8080/          # 200
curl -s -o /dev/null -w '%{http_code}\n' http://10.77.0.2:8080/metrics   # 404
```

## Variant A: quick tunnel

1. **Try it without starting anything:**

   ```
   D2_DRY_RUN=1 deploy/tunnel.sh quick 5
   ```

   It runs the checks and prints the exact command, and starts nothing:

   ```
   + timeout --foreground --signal=INT --kill-after=40s 5m cloudflared tunnel --no-autoupdate --metrics 127.0.0.1:20241 --url http://10.77.0.2:8080
   ```

2. **Start it, for 5 minutes:**

   ```
   deploy/tunnel.sh quick 5
   ```

   - **Checks first,** each printed with `ok`, and the script stops with the reason if one fails:
     `cloudflared` is installed; the virtual machine runs; `http://10.77.0.2:8080/` answers `200`;
     `/metrics` answers `404`; no tunnel of this script runs already; there is no `config.yml` or
     `config.yaml` in the directories `cloudflared` searches by default (`~/.cloudflared`,
     `~/.cloudflare-warp`, `~/cloudflare-warp`, `/etc/cloudflared`, `/usr/local/etc/cloudflared`).
     Earlier Cloudflare documentation said quick tunnels are not supported while such a file
     exists [2]; today's page no longer says so [1], the check stays as a precaution. Then a warning
     if `TRUSTED_PROXY` is not set in the guest.
   - **The question:** "The site at 10.77.0.2:8080 will be reachable by anyone on the Internet who has
     the address, for at most 5 minutes. Only synthetic data may be in it." Type `yes`; anything else
     starts nothing.
   - **Then** `cloudflared`'s own output, copied to `~/.local/share/d2-vm/tunnel.log`. Among its first
     lines is a box with the address; the script prints it once more on its own line:

     ```
     PUBLIC ADDRESS: https://<words>.trycloudflare.com
     ```

   - **What it changes:** one process on the laptop with outgoing connections to Cloudflare, and a
     local counter page on `127.0.0.1:20241` (loopback only). Nothing listens on the laptop for the
     Internet, no router port is opened, no file outside `~/.local/share/d2-vm/` is written.

3. **Check from outside:** open the address on a phone **on mobile data** (Wi-Fi of the same router
   would not prove anything). And from the laptop:

   ```
   curl -s -o /dev/null -w '%{http_code}\n' https://<words>.trycloudflare.com/          # 200
   curl -s -o /dev/null -w '%{http_code}\n' https://<words>.trycloudflare.com/metrics   # 404
   ```

4. **While it runs**, in a second terminal: `deploy/tunnel.sh status` prints the pid, the start time,
   the address and `cloudflared`'s counters (`cloudflared_tunnel_total_requests`,
   `cloudflared_tunnel_request_errors`, `cloudflared_tunnel_concurrent_requests_per_tunnel`,
   `cloudflared_tunnel_ha_connections`; the names are those of Cloudflare's metrics page [5]; owner:
   compare with `curl -s http://127.0.0.1:20241/metrics | grep '^cloudflared_tunnel'` and correct
   here if they differ).

5. **When it ends** (time limit, Ctrl-C or `deploy/tunnel.sh stop`), the script prints

   ```
   tunnel closed after N s (exit status S; 124 means the time limit ended it)
   connections the guest accepted meanwhile: R (one per request, plus any SSH sessions you opened)
   ```

   R is the request count without any counter in the program: the server answers one request per
   connection, so the guest kernel's count of accepted connections is the count of requests.

## Variant B: named tunnel, one-time setup

Needs a domain you own. All of these are owner steps, done once.

1. **Add the domain to Cloudflare** on a free account and change its name servers at the registrar
   to the two Cloudflare gives you ("Before you publish an application through your tunnel, you must
   add a website to Cloudflare" [3]). The change can take hours. Undo: remove the site in the
   dashboard and set the old name servers back.
2. **Log in from the laptop:**

   ```
   cloudflared tunnel login
   ```

   It opens a browser, you choose the domain, and it writes the account certificate `cert.pem` into
   `~/.cloudflared/` [4]. That file lets this laptop create tunnels and DNS records for the domain:
   keep it out of every repository. Undo: delete it (`rm ~/.cloudflared/cert.pem`).
3. **Create the tunnel:**

   ```
   cloudflared tunnel create d2-marathon
   ```

   It prints the tunnel's UUID and writes the credentials file `~/.cloudflared/<UUID>.json` [4]. Move
   it next to the virtual machine's other state, so that the default directory holds no tunnel
   configuration (the quick tunnel's check above):

   ```
   mkdir -p ~/.local/share/d2-vm/cloudflared
   mv ~/.cloudflared/<UUID>.json ~/.local/share/d2-vm/cloudflared/
   chmod 600 ~/.local/share/d2-vm/cloudflared/<UUID>.json
   ```

4. **Point the name at the tunnel:**

   ```
   cloudflared tunnel route dns d2-marathon marathon.<your domain>
   ```

   It creates a CNAME record `marathon.<your domain>` → `<UUID>.cfargotunnel.com` [4].
5. **Write the configuration:**

   ```
   cp deploy/tunnel/config.yml.example ~/.local/share/d2-vm/cloudflared/config.yml
   ```

   and replace the marked values (the UUID twice, the state directory, the domain). The file is the
   complete list of what is exposed: one hostname to `http://10.77.0.2:8080`, and `http_status:404`
   for anything else, which must be the last rule [8]. `deploy/tunnel.sh named` refuses to start
   while a `<placeholder>` is left or any other `service:` appears, and runs
   `cloudflared tunnel --config … ingress validate` [8].
6. **Run it:** `D2_DRY_RUN=1 deploy/tunnel.sh named 5`, then `deploy/tunnel.sh named 5`. Same checks,
   same question, same end as variant A; the address is `https://marathon.<your domain>`. The
   command is `cloudflared tunnel --no-autoupdate --metrics 127.0.0.1:20241 --config <file> run`
   under the same `timeout`; with a `tunnel:` key in the file, `run` needs no name [8].

## Watching it

`btop` reads what the kernel already counts for every process and every interface; nothing is added
to the server. Keys are those of `btop`'s help window (`F1` or `?`) [10]: `1` `2` `3` `4` show or hide the
CPU, memory, network and process boxes, `b` and `n` pick the previous or next network device, `f` or
`/` enters a process filter, `Up`/`Down` select a process, `Enter` shows the selected process in
detail, `c` switches a process's CPU % between "of one core" and "of the whole machine", `q` quits.

### 1. From the laptop, with nothing in the guest

```
deploy/btop.sh laptop        # btop -f qemu
```

The whole virtual machine is one process, `qemu-system-x86_64`, so the filtered process list shows
all CPU and memory the machine uses: the server, the guest kernel and the virtual devices together.

- **CPU:** the QEMU process; by default a process's CPU % is of all 16 logical CPUs, so a fully busy
  vCPU is about 6 %; press `c` to see it as about 100 % of one core. In the CPU box, logical CPU 14
  is the guest's vCPU (`deploy/vm.sh` pins it there), 12 and 13 carry QEMU's other threads.
- **Memory:** what the guest has touched so far, page cache included, up to its 1 GB plus QEMU's own
  overhead. It does not shrink when the guest frees memory, so it is not the server's own use.
- **Network:** press `b` or `n` until the network box is titled `d2tap0`. Every byte on it is traffic
  between the laptop and the guest, which during the test is the tunnel's requests and the server's
  answers (plus your SSH session, if one is open). On the laptop's side of the link "download" is
  what the guest sends (answers), "upload" what it receives (requests).
- The filter matches the name, the command line, the user and the pid [14], so `btop`'s own line
  (its command line contains `qemu`) appears too; ignore it.

**The tunnel's own cost**, on the laptop: `deploy/btop.sh laptop cloudflared` (`btop -f cloudflared`).
It shows `cloudflared` (and the `timeout` that watches it); its CPU and memory are the price of the
tunnel, paid by the laptop and not by the guest's vCPU.

### 2. Inside the guest, over SSH

```
deploy/btop.sh guest         # ssh -t … d2-vm btop --utf-force
```

Here the server is the only workload, so every box is about the application: the CPU box is the one
vCPU, the memory box the guest's 960 MB, the network box `eth0`, whose traffic is the public traffic
(plus this SSH session), and the disk part of the memory box shows the journal's writes (`i`
switches to larger I/O graphs).

Debian's `btop` 1.3.2 has no `-f` option (it came in a later version; `btop --help` of 1.3.2 lists
none [15]), so filter by keys: `f`, type `d2-web-server`, `Enter`; then `Down` to select the server
and `Enter` for its detail: its own CPU, memory and number of threads (3 on the one-vCPU guest: the event loop and its two helpers; `LOOPS` + 2 in general).

### 3. The request rate, without any counter in the program

The server answers one request per connection (`docs/HTTP.md`), so the kernel's count of accepted
TCP connections (`PassiveOpens`) is the request count. In the guest, once a second:

```
ssh -t -F ~/.local/share/d2-vm/ssh_config d2-vm watch -n 1 nstat -z TcpPassiveOpens
```

`nstat` (from `iproute2`, in the guest image) prints how much the counter grew since its previous
call, so each screen shows the requests of the last second. `deploy/vm.sh ssh nstat -az TcpPassiveOpens`
prints the absolute value. `loadgen kernel` prints the same counter as `passive_opens=`
(`docs/LOADGEN.md`), but for the machine it runs on; on the laptop that is the client side, so use
`nstat` in the guest. SSH connections are counted too; a few are negligible.

## Stopping

From mildest to strongest:

1. **Ctrl-C** in the terminal of `deploy/tunnel.sh`. `cloudflared` stops taking requests and waits
   up to its grace period (30 s by default) for those in progress; a second Ctrl-C ends the wait [2].
2. **`deploy/tunnel.sh stop`** from any terminal: SIGINT to the recorded process and to
   `cloudflared`, then SIGKILL after 5 s. It also warns about any other `cloudflared` you started by
   hand.
3. **`deploy/vm.sh stop`**: the guest shuts down; the public address then only returns errors.

The time limit ends the tunnel in any case: `timeout` sends SIGINT after the given minutes and
SIGKILL 40 s later if `cloudflared` is still there.

## What the server sees behind the tunnel

To be confirmed by the owner with exercise 6 of `docs/CAPTURE.md` (`deploy/capture.sh save 30`
while a phone opens the public address) and recorded here.

| Fact | Consequence |
|---|---|
| The TCP peer of every public request is `10.77.0.1`, the laptop | per-client limits must not count by the peer address for public traffic, or all visitors are one |
| The visitor's address arrives in `CF-Connecting-IP` [16] | believed only when the TCP peer is the trusted proxy (#59, `TRUSTED_PROXY`); from any other peer it is text the client wrote. "Visitor IP headers are not authentication credentials" [16] |
| `X-Forwarded-For` may contain entries the client wrote | not used: "An authenticated origin connection does not make client-supplied entries in `X-Forwarded-For` trustworthy" [16] |
| `X-Forwarded-Proto: https` is set by Cloudflare: "If the client set a different value, it will be overwritten" [16] | the cookies (`src/router.rs`, `src/account_api.rs`) add `Secure` when they see it, from any peer; through the tunnel that is right. `abuse-protection` may make it depend on the trusted peer too |
| The `Host` header is the public name | any future host check needs the public name as a setting in `deploy/guest/env` |
| Cloudflare adds about ten request headers (`Cf-Ray`, `CF-Visitor`, `CF-IPCountry`, `CDN-Loop`, …) [16] | requests are a few hundred bytes larger; the 4,096 B head limit is not at risk |
| Cloudflare may recompress an answer and then turns a strong `ETag` into a weak one (`W/"…"`) or removes it [17] | `If-None-Match` is compared as an exact string, so a weakened tag would never match and every poll would get a full `200`. Watch for it in the capture; `state-protocol` and `page-delivery` decide the remedy |

Captured by the owner:

| | |
|---|---|
| Date, variant | |
| Header names the server received (names only, never values) | |
| Did the registration cookie carry `Secure` through the public address? | |
| `ETag` as the browser received it: strong or `W/` | |

## Cache rules (variant B only)

Where: the Cloudflare dashboard, the zone, Caching, Cache Rules; the free plan has 10 [7]. By
default Cloudflare caches by file extension, and not HTML or JSON; nothing is cached when the answer
has `Set-Cookie`, when `Cache-Control` is `private`, `no-store`, `no-cache` or `max-age=0`, or when the
method is not GET [6]. The principle: **the origin's `Cache-Control` decides the lifetime; a rule only
makes HTML and JSON eligible.** The values come from `page-delivery` and `state-protocol`.

| Path | Origin `Cache-Control` | Rule | Expected `cf-cache-status` on the second request |
|---|---|---|---|
| `/` | from `page-delivery` | eligible for cache; edge lifetime: use the origin's header | `HIT` |
| `/s`, `/s/<N>`, `/api/state` | from `state-protocol` (`/s` sends `max-age=5` today) | eligible for cache; edge lifetime: use the origin's header | `HIT` |
| every other `/api/` path | `no-store` | bypass cache (one rule, placed first) | `DYNAMIC` or `BYPASS` |

Check, twice in a row: `curl -s -o /dev/null -D- https://marathon.<your domain>/` and look at
`cf-cache-status`, `age`, `etag` and `cache-control`. Results (owner):

| Path | First request | Second request |
|---|---|---|
| `/` | | |
| `/s` | | |

## After the test

1. **Stop the tunnel** if it has not ended (`deploy/tunnel.sh stop`); `deploy/tunnel.sh status`
   says `no tunnel of this script is running`.
2. **Confirm the public address no longer answers:**
   `curl -s -o /dev/null -w '%{http_code}\n' https://<address>/` prints an error status or `000`,
   not `200`. A quick tunnel's address is gone for good; the next start gets a new one.
3. **Delete the test registrations:** they may contain whatever visitors typed. The simplest is a
   fresh guest: `deploy/vm.sh destroy`, `create`, `start`, `wait`, `deploy/deploy.sh` (the image is
   kept, so no download). The journal backups in `/var/lib/d2/backup/` go with the disk.
4. **Variant B, optional:** delete the DNS record `marathon` in the dashboard, and the tunnel with
   `cloudflared tunnel delete d2-marathon` ("A tunnel cannot be deleted if it has active
   connections" [4b]); then `rm -r ~/.local/share/d2-vm/cloudflared ~/.cloudflared`.
5. **Undo the laptop:** `sudo pacman -Rns cloudflared` if no further test is planned. The tunnel log
   `~/.local/share/d2-vm/tunnel.log` holds what `cloudflared` printed at its default log level,
   `info` [2]; read it before keeping it, and delete it if it names anything about visitors.

## Sources (read on 2026-12-22)

1. Quick Tunnels, https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/do-more-with-tunnels/trycloudflare/ (modified 2026-12-21).
2. Run parameters (`--no-autoupdate`, `--metrics`, `--config`, `--grace-period` default 30 s and the second signal, `--loglevel` default `info`), https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/configure-tunnels/run-parameters/ (modified 2026-04-17). The earlier statement that quick tunnels are "not supported if a config.yaml configuration file is present in the .cloudflared directory" is from earlier versions of [1], as found by a web search; the list of searched directories is from `cloudflared`'s own log output quoted in search results, not from a Cloudflare page.
3. Create a remotely-managed tunnel (prerequisite: add a website), https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/get-started/create-remote-tunnel/ (modified 2026-06-23).
4. Set up a locally-managed tunnel (`login` and `cert.pem`, `create` and the credentials file, `route dns` and the CNAME), https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/do-more-with-tunnels/local-management/create-local-tunnel/ (modified 2026-10-13). [4b] Useful commands (`delete`, `-f`), https://developers.cloudflare.com/tunnel/features/locally-managed-tunnels/tunnel-useful-commands/ (modified 2026-12-21).
5. Tunnel metrics, https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/monitor-tunnels/metrics/ (modified 2026-04-17).
6. Default cache behavior, https://developers.cloudflare.com/cache/concepts/default-cache-behavior/ (modified 2026-12-22).
7. Cache Rules, https://developers.cloudflare.com/cache/how-to/cache-rules/ (modified 2026-08-14): 10 rules on the free plan.
8. Configuration file (catch-all rule, `ingress validate`, the `tunnel:` key used by a bare `run`), https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/do-more-with-tunnels/local-management/configuration-file/ (modified 2026-11-10).
9. Arch package files, https://archlinux.org/packages/extra/x86_64/cloudflared/files/: `usr/bin/cloudflared` and `usr/share/man/man1/cloudflared.1.gz` only.
10. `btop` 1.4.7 on the laptop: `btop --help` (`-f, --filter`), `btop --default-config` (`update_ms = 2000`, `proc_per_core = false`), and the help window's key list, https://raw.githubusercontent.com/aristocratos/btop/v1.4.7/src/btop_menu.cpp; the same keys in 1.3.2: https://raw.githubusercontent.com/aristocratos/btop/v1.3.2/src/btop_menu.cpp.
11. https://packages.debian.org/trixie/amd64/btop/download: `btop_1.3.2-0.1_amd64.deb`, 535,120 bytes, SHA-256 `8a36a753580e57877cc6abd674e394ff395030dec7075871974e97cb9f18b626`.
12. https://packages.debian.org/trixie/btop: version 1.3.2-0.1, depends on `libc6 (>= 2.38)`, `libgcc-s1 (>= 3.3.1)`, `libstdc++6 (>= 13.1)`; installed size 1,609.0 kB.
13. The image's package list, https://cloud.debian.org/images/cloud/trixie/20261217-2695/debian-13-genericcloud-amd64-20261217-2695.json: `libc6` 2.41-12+deb13u6, `libgcc-s1` and `libstdc++6` 14.2.0-19, `iproute2` 6.15.0-1, `procps` 2:4.0.4-9; no `btop`.
14. `matches_filter`, https://raw.githubusercontent.com/aristocratos/btop/v1.4.7/src/btop_shared.cpp: pid, name, command line and user, case-insensitive substring.
15. `argumentParser`, https://raw.githubusercontent.com/aristocratos/btop/v1.3.2/src/btop.cpp: `-h`, `-v`, `-lc`, `-t`, `+t`, `-p`, `-u`, `--utf-force`, `--debug`.
16. Cloudflare HTTP headers, https://developers.cloudflare.com/fundamentals/reference/http-headers/ (modified 2026-12-08).
17. ETag headers, https://developers.cloudflare.com/cache/reference/etag-headers/ (modified 2026-09-30).
