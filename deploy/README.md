# deploy/

The reference virtual machine and the deployment of the server into it. The full guide is
[docs/DEPLOYMENT.md](../docs/DEPLOYMENT.md).

Steps marked **OWNER** change the laptop (they need `sudo`, download an image, or start a virtual
machine). Only the owner runs them; everyone else may run `help`, `seed` and any subcommand with
`D2_DRY_RUN=1`, which prints the commands and changes nothing.

| File | What it is |
|---|---|
| `vm.sh` | one script with a subcommand per step: `net-up`/`net-down` (**OWNER**, sudo), `fetch`, `create`, `start` (**OWNER**), `seed`, `wait`, `status`, `ssh`, `console`, `stop`, `kill`, `destroy` |
| `vm/user-data.tmpl` | cloud-init configuration for the first boot: the `ops` admin user with the generated SSH key, the `d2` service user, the directories, a journal size limit |
| `vm/network-config` | the guest's static address `10.77.0.2/24` on `eth0`, no gateway, no DNS |
| `vm/guard.nft` | nftables table `inet d2guard`, loaded by `net-up` (**OWNER**, sudo): the guest may not open connections to the laptop and its traffic is never routed onwards |
| `deploy.sh` | deploys the static build (`./scripts/dev.sh build-static`, `.bin/server-static`; it refuses a dynamically linked one) into the running machine (**OWNER**): `push [executable]`, `rollback`, `status`; `D2_DRY_RUN=1` prints all 12 steps and contacts nothing |
| `tunnel.sh` | the public test (**OWNER**): `quick [minutes]` (no account, random `trycloudflare.com` address) or `named [minutes]` (own domain), `stop` (the kill switch), `status`; forwards only `http://10.77.0.2:8080`, at most 120 minutes, asks for `yes`; runbook [docs/PUBLIC-TEST.md](../docs/PUBLIC-TEST.md) |
| `online-test/` | the online load test (**OWNER**): `visitors.js` (k6, read-only, profiles `smoke`, `visitors`, `arrivals`) and `run.sh` (`local`/`cloud <URL> <profile>`, only our own tunnel's address, only `smoke` on `trycloudflare.com`, top rate from the measured uplink; `counters`, `compare`, `ceiling`, `stop`); runbook [docs/PUBLIC-TEST.md](../docs/PUBLIC-TEST.md), part 2 |
| `tunnel/config.yml.example` | the named tunnel's configuration, copied to `<state dir>/cloudflared/config.yml`; credentials stay there and are never committed |
| `btop.sh` | watching with `btop`: `laptop [filter]` (`btop -f qemu`), `guest` (over SSH); `fetch`, `install`, `remove` (**OWNER**) put Debian's pinned `btop` package into the guest, which has no Internet access |
| `load.sh` | puts load on the server in the guest straight from the laptop, to watch the machine in `btop`: `load.sh [SECONDS] [REQUEST] [RATE]`. A demonstration, not a benchmark; refuses while a tunnel is open or the server's limits are on, and limits itself while the laptop tracks connections to the guest (`vm/guard.nft` switches that tracking off at the next `vm.sh net-up`) |
| `capture.sh` | captures the traffic on `d2tap0` for Wireshark: `live`, `save [seconds]`, `summary <file>`, `one <path>`; no root needed (group `wireshark`); captures go to `<state dir>/captures/` and are never committed. The exercises are in [docs/CAPTURE.md](../docs/CAPTURE.md) |
| `guest/d2.service` | the systemd unit, installed as `/etc/systemd/system/d2.service` |
| `guest/env` | the server's settings (`ADDR`, `DATA`), installed as `/etc/d2/env` |

The machine's state (disk, keys, logs) lives outside the repository, in
`${D2_VM_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/d2-vm}`, so all worktrees share one machine.
