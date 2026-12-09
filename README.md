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
`alerts` as IPP names them, whether it is the `default`, and its `troubles` as a person reads them:
`{severity, text}`), the `jobs` in the queue (`id`, `printer`, `user`, `size`, `submitted`), and the
`error` of the last reading. CUPS is read every 3 s while a job is in the queue, every 30 s otherwise.

## Occurrences

`printers.attention` (40) when a printer needs a hand — out of paper, a paper jam, out of toner or ink, a
door open, the output tray full, stopped —; `printers.supply.low` (30) when toner or ink runs low;
`printers.job.done` (10) when a job left the queue. Each is told once, when it comes; the first reading
tells nothing.

## Commands

`printers.job.cancel` cancels the job `id`, or every job of a `printer`. `printers.default.set` makes a
printer the account's default (`lpoptions -d`). `printers.enable.set` starts or stops a printer, which CUPS
allows only to its administrators. `printers.test` prints CUPS's test page.

`cargo run --example read` reads CUPS once and prints what it found.

Licensed under the Apache License 2.0.
