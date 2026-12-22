# Watching the traffic in Wireshark

The tap device `d2tap0` (see [DEPLOYMENT.md](DEPLOYMENT.md)) is a virtual Ethernet cable between
the laptop (`10.77.0.1`) and the virtual machine (`10.77.0.2`). Every frame to and from the guest
crosses it, so a capture on the laptop's end shows exactly what a real link would carry: the
handshake, the request, the answer and the close. This guide turns several claims of the project
into packets that can be counted.

`deploy/capture.sh` keeps the interface, the filter and the output folder in one place:

```
deploy/capture.sh live [filter]               open Wireshark capturing on d2tap0
deploy/capture.sh save [seconds] [filter]     capture with tshark for N seconds (default 30) into a new file
deploy/capture.sh summary <file>              TCP conversations and totals of a saved capture
deploy/capture.sh one <path> [curl option...] capture exactly one request and print its packets
```

The default capture filter is `tcp port 8080`: only the web server, without SSH and the monitoring
scrapes on ports 9100 and 9101. Captures go to `$VM_DIR/captures/` (the state directory of
`deploy/vm.sh`, outside the repository). `D2_DRY_RUN=1` prints the commands and runs none of them.

No root is needed: `dumpcap`, which Wireshark and tshark use to capture, has the capabilities
`cap_net_raw` and `cap_net_admin`, and members of the group `wireshark` may run it. The machine
must be up: `deploy/vm.sh net-up`, `deploy/vm.sh start`, `deploy/vm.sh wait`, and a deployed
server (`deploy/deploy.sh`).

**Captures are never committed.** A capture of a registration contains the form fields in clear
text. All data here is synthetic, but the rule stands; `.gitignore` excludes `*.pcap` and
`*.pcapng`.

## What to show at the defence

Four things, each visible in a single capture of two or three requests. Start
`deploy/capture.sh live`, then in another terminal:

```
curl -s -o /dev/null http://10.77.0.2:8080/api/state http://10.77.0.2:8080/api/state
TAG=$(curl -s -D - -o /dev/null http://10.77.0.2:8080/api/state | tr -d '\r' | sed -n 's/^ETag: *//p')
curl -s -D - -H "If-None-Match: $TAG" http://10.77.0.2:8080/api/state
```

(`curl -sI http://10.77.0.2:8080/api/state` shows the same `ETag`: a `HEAD` has the headers of the `GET` and no body.)

| What | Display filter to type | What the packets show |
|---|---|---|
| The three-way handshake | `tcp.flags.syn == 1` | per connection two packets: `SYN` from the laptop, `SYN, ACK` from the guest; the third packet, the `ACK`, follows in the full list. Open the `SYN` and read the options: MSS, window scale, SACK permitted, timestamps |
| One request per connection | `tcp.flags.syn == 1 && tcp.flags.ack == 0`, then `http.request` | both filters show the same number of packets: every request opened its own connection. curl's two requests above asked, as HTTP/1.1 clients do, to keep the connection; the server answered with `Connection: close` and closed it anyway, so curl had to connect a second time. Statistics, Conversations, TCP: one row per request |
| The close | `tcp.flags.fin == 1` | two `FIN` per connection, and the first comes from port 8080: the server closes right after its answer. Then the client's `FIN` and the server's last `ACK`. `tcp.flags.reset == 1` shows nothing: no connection is torn down with a reset |
| A 304 without a body | `http.response.code == 304`, then `http.response.code == 304 && !http.file_data` | one packet whose TCP payload is 60 bytes (74 before #99 dropped the reason phrase and the spaces after the colons): the status line, `Connection:close`, the `ETag` and the blank line. No `Content-Length` and no body: a `304` never has one (RFC 9110, section 15.4.5). The second filter still finds it, because the packet has no "File Data" part. Right click, Follow, TCP Stream shows the whole conversation as text |

The answer is what the server is built to do: it answers one request per connection and closes.
It holds no idle connections at all, and the capture shows the price: about ten packets around a
60-byte answer (exercise 1).

## How to read a capture

**Capture filter versus display filter.** The capture filter (`-f "tcp port 8080"`, the field
next to the interface list) is BPF syntax and decides what is recorded at all; anything it drops is
gone. The display filter (the bar above the packet list) is Wireshark's own syntax and only hides
packets; it can be changed at any time. Port 8080 is on Wireshark's list of HTTP ports, so the
requests are decoded as HTTP without any setting.

| Display filter | Shows |
|---|---|
| `tcp.flags.syn == 1` | the first two packets of every handshake |
| `tcp.flags.syn == 1 && tcp.flags.ack == 0` | one packet per connection: count the connections |
| `tcp.flags.fin == 1` | the closing packets |
| `http` | the HTTP requests and answers; `http.request` only the requests |
| `http.response.code == 304` | the "nothing new" answers |
| `tcp.len > 0` | only the packets that carry data |
| `tcp.stream eq 0` | the first connection; the number is in every TCP packet as "Stream index" |
| `tcp.analysis.retransmission` | resent segments; on this link it should show nothing |

- **Follow TCP stream** (right click on a packet, Follow, TCP Stream): the bytes of one connection
  as text, the request in one colour and the answer in the other.
- **Statistics, Conversations, TCP**: one row per connection with packets and bytes in each
  direction.
- **Statistics, I/O Graphs**: packets or bytes per interval, useful during a load test.
- **`tcp.analysis.initial_rtt`**: in every packet of a connection, the time from the `SYN` to the
  `ACK` that completed the handshake. Add it as a column (right click, Apply as Column).
- **`http.time`**: in an answer, the time since its request. Exercise 4 compares it.

Two things will look like bugs and are not:

- **Segmentation offload.** By default the guest hands the laptop "segments" of up to 64 KB and
  the laptop does the same in the other direction, because both ends are software. Such frames
  never exist on a real wire. For the exercises about segments, restart the machine with
  `deploy/vm.sh stop` and `deploy/vm.sh start --no-offload`; for load tests use the default.
- **Checksum offload.** Packets sent by the laptop may be shown with an "incorrect checksum",
  because the checksum would have been filled in by a network card that does not exist here. It
  is an artefact of where the capture is taken, not an error.

## The exercises

Each exercise has a purpose, a command, what to look at and a table to fill in with the measured
numbers. Expected values are estimates, to be checked, not trusted.

### 1. One "nothing new" poll, packet by packet

Purpose: the real wire cost of the "nothing new" answer, 60 bytes since #99 (74 in `docs/BASELINE.md`).

```
TAG=$(curl -s -D - -o /dev/null http://10.77.0.2:8080/api/state | tr -d '\r' | sed -n 's/^ETag: *//p')
deploy/capture.sh one /api/state -H "If-None-Match: $TAG"
```

`one` starts tshark in the background, sends the request with curl (the options after the path go
to curl), waits for tshark to finish and prints one line per packet: number, time, sender, TCP
flags, frame length, TCP payload length, then the totals. Look at the direction of each packet,
the flags, and which packet carries the 60 bytes. Display filter in Wireshark: `tcp.len > 0` for
the two packets with data.

Expected (estimate): `SYN` 74 bytes, `SYN, ACK` 74, `ACK` 66, request 66 plus the request, `ACK`
66, answer 66 plus 60, then `FIN` and `ACK` packets of 66 each: about 10 packets and roughly 600
bytes of TCP/IP and Ethernet around the 60-byte answer. A frame of 66 bytes is 14 of Ethernet, 20
of IPv4 and 32 of TCP (20 plus 12 of the timestamp option).

| no | from | flags | frame bytes | payload bytes |
|---|---|---|---|---|
| | | | | |

| Total | Laptop to guest | Guest to laptop |
|---|---|---|
| packets | | |
| bytes on the wire | | |
| bytes of HTTP payload | | |
| payload / wire | | |

### 2. One page load, without offload

Purpose: does the page fit in the first round trip, that is, does the server send every segment
before the client's first acknowledgement arrives?

```
deploy/vm.sh stop && deploy/vm.sh start --no-offload && deploy/vm.sh wait
deploy/capture.sh one /
```

Look at the MSS and the window scale in the two `SYN` packets (filter `tcp.flags.syn == 1`, open
"Options"); count the segments of the answer (`tcp.srcport == 8080 && tcp.len > 0`); find the
first `ACK` from the laptop that acknowledges answer data. The initial congestion window is 10
segments, about 14,480 bytes of payload at an MSS of 1,448. On 2026-12-22 the answer to `GET /`
was 35,608 bytes of TCP payload (measured on the loopback interface, below), so expect more than
10 segments and a pause for an acknowledgement; making the page fit is the task of
`page-delivery`, this exercise only measures it.

| MSS laptop / guest | Window scale laptop / guest | Answer bytes | Segments | Segments sent before the first ACK | Fits the first round trip? |
|---|---|---|---|---|---|
| | | | | | |

### 3. The same page load with offload

Purpose: see what segmentation offload does to the picture.

```
deploy/vm.sh stop && deploy/vm.sh start && deploy/vm.sh wait
deploy/capture.sh one /
```

The same answer now appears as one or two large frames, far above the MSS of the handshake.

| Frames carrying the answer | Largest frame (bytes) |
|---|---|
| | |

### 4. A registration

Purpose: the gap between request and answer for a registration is the journal write and its
fsync; next to the same gap for a poll it can be seen and measured.

```
deploy/capture.sh save 20
# in another terminal, within the 20 seconds:
python3 test/fill.py half --url http://10.77.0.2:8080
deploy/capture.sh summary <the file save printed>
```

(Or register once through the form in a browser at `http://10.77.0.2:8080`.
`python3 test/fill.py empty --url http://10.77.0.2:8080` cancels what `fill.py` registered.)
Open the file in Wireshark and filter `http.request.method == "POST"` for the registrations and
`http.response.code == 304` for the polls; add `http.time` as a column. It is the time from the
last packet of the request to the first packet of the answer.

| | `http.time` (ms), median of several | number of samples |
|---|---|---|
| registration (`POST /api/register`) | | |
| poll (`GET /api/state`, 304) | | |
| difference: journal write and fsync | | |

### 5. Who closes first

Purpose: which side ends up holding the connection in the time-wait state.

Use any capture from exercise 1 and the filter `tcp.flags.fin == 1`. The first `FIN` comes from
`10.77.0.2:8080`: the server sends its answer with `Connection: close` and closes at once. The
side that closes first keeps the connection in `TIME-WAIT` for a minute, so it is the server's
kernel that holds it, and the client's port is free at once. In the guest,
`deploy/vm.sh ssh ss -tan state time-wait` lists them; it is the count in the "TCP sockets" panel
of the monitoring (#88).

| First FIN from | Last ACK from | `TIME-WAIT` entries in the guest right after 100 polls |
|---|---|---|
| | | |

### 6. Through the tunnel (after #91)

Purpose: see what the public path adds. `deploy/capture.sh one` cannot do this, because the
request has to come from the tunnel; use `deploy/capture.sh save 30` while a browser opens the
public address.

The peer is now `10.77.0.1`, the tunnel daemon on the laptop, for every visitor. Follow the TCP
stream of a request: this part is plain HTTP (HTTPS ends at the tunnel), so the **names** of the
request headers that Cloudflare and the tunnel added can be read. Write down only the names, not
the values: they contain the visitor's address.

| Header names added by the tunnel |
|---|
| |

## A reference capture on the loopback interface

Taken on 2026-12-22 while this guide was written, **not on the virtual machine**: a server started
on the laptop on a free port with a temporary data folder, captured on `lo` with
`D2_TAP=lo D2_GUEST_IP=127.0.0.1 D2_PORT=<port> deploy/capture.sh one /api/state -H "If-None-Match: <tag>"`.
Both ends are the laptop, so both addresses are `127.0.0.1` and only the ports tell the sides
apart (the server's port was 37867). Linux gives `lo` frames a 14-byte Ethernet header, so the
frame sizes are those of a real link; the times are not (microseconds instead of a link's RTT).
It was taken before #99: the answer in packet 6 was then 74 bytes with the reason phrase
`Not Modified`; the same capture today carries the 60-byte answer, 14 bytes fewer in that packet.

```
no   time       from                  flags         frame  payload
1    0.000000   127.0.0.1:46990       ··········S·     74        0   SYN, client
2    0.000014   127.0.0.1:37867       ·······A··S·     74        0   SYN, ACK, server
3    0.000028   127.0.0.1:46990       ·······A····     66        0   ACK: connection open
4    0.000082   127.0.0.1:46990       ·······AP···    189      123   GET /api/state, If-None-Match
5    0.000089   127.0.0.1:37867       ·······A····     66        0
6    0.000146   127.0.0.1:37867       ·······AP···    140       74   304 Not Modified, no body
7    0.000159   127.0.0.1:46990       ·······A····     66        0
8    0.000175   127.0.0.1:37867       ·······A···F     66        0   the server closes first
9    0.000197   127.0.0.1:46990       ·······A···F     66        0   the client closes
10   0.000211   127.0.0.1:37867       ·······A····     66        0   last ACK
total: 10 packets, 873 bytes on the wire, 197 bytes of TCP payload
```

The 74-byte answer costs 10 packets and 873 bytes on the wire, 676 of them headers, and the
123-byte request is curl's (a browser sends more). Two polls with one curl command gave two
connections of 10 packets each (`tcp.flags.syn == 1 && tcp.flags.ack == 0` and `http.request`
both counted 2). On `lo` the page arrived in two segments of 32,768 and 2,840 bytes, because the
loopback MTU is 65,536; exercise 2 measures it at a real MSS.

## Results

Fill in after running the exercises on the virtual machine.

| | |
|---|---|
| Date | |
| Server version (the release id from `deploy/deploy.sh status`, or `d2_build_info` once the metrics report it) | |
| Offload | on / off (`--no-offload`) |

The tables of exercises 1, 2 and 4 above, filled in, are the results; the total of exercise 1 is
the real cost of one poll that `state-protocol` needs.
