# printers

A Yoke Plugin for the printers CUPS knows and their jobs: their state, their alerts, the queue, and the few
things a person does to them — cancel a job, choose the default printer, stop and start a printer, print a
test page. It speaks to CUPS through its own commands (`lpstat`, `cancel`, `lpoptions`, `lp`,
`cupsenable`, `cupsdisable`), read with `LC_ALL=C`.

| | |
| --- | --- |
| questions | `printers.status` |
| streams | `printers.status`: the same record, at every change |
| commands | `printers.job.cancel` `{id \| printer}` · `printers.default.set` `{name}` · `printers.enable.set` `{name, on}` · `printers.test` `{name}` |
| occurrences | `printers.attention`, `printers.supply.low`, `printers.job.done` |

Every payload is JSON and states `schema`.

## The status

A question and a stream of the same record, with a `sequence`: whether CUPS is `running`, the `default`
printer, every printer (`name`, `description`, `location`, `device`, `state`: `idle`, `printing` or
`stopped`, the `job` it prints, whether it is `accepting` jobs, the `message` of a stopped one, its
`alerts` as IPP names them, whether it is the `default`, whether it is `reachable`, and its `troubles` as
a person reads them: `{severity, text}`), the `jobs` in the queue (`id`, `printer`, `user`, `size`, `submitted`), and the
`error` of the last reading. CUPS is read every 3 s while a job is in the queue, every 30 s otherwise.

## Whether a printer is on

CUPS does not know whether a printer is switched on: it finds out when it sends it a job, and until then it
calls a printer that is off `idle`. So at every reading the Plugin tries each printer where its device URI
says it is reached, all at once:

| Device URI | Tried by |
| --- | --- |
| `lpd://`, `ipp://`, `ipps://`, `http://`, `https://`, `socket://` | a TCP connection to its host, on the URI's port or the scheme's own (515, 631, 443, 9100), given 1 s |
| `usb://` | the device on the USB bus (`/sys/bus/usb/devices`), by its serial number, else by its make and model |
| anything else (`dnssd://`, a file, a driver's own scheme) | nothing: `reachable` is `null` |

`reachable` is `true`, `false` or `null`. A printer that does not answer has the trouble "off or
unreachable". An answer says the printer is on and on the network, not that it is ready to print.

## Occurrences

`printers.attention` (40) when a printer needs a hand — out of paper, a paper jam, out of toner or ink, a
door open, the output tray full, stopped, off or unreachable —, and (10) when a printer that did not answer
answers again; `printers.supply.low` (30) when toner or ink runs low;
`printers.job.done` (10) when a job left the queue. Each is told once, when it comes; the first reading
tells nothing.

## Commands

`printers.job.cancel` cancels the job `id`, or every job of a `printer`. `printers.default.set` makes a
printer the account's default (`lpoptions -d`). `printers.enable.set` starts or stops a printer, which CUPS
allows only to its administrators. `printers.test` prints CUPS's test page.

`cargo run --example read` reads CUPS once and prints what it found.

Licensed under the Apache License 2.0.
