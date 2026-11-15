# Luxair Monitor

Luxair Monitor checks a flight's estimated departure time and notifies you when it changes. It runs in a terminal and shows the flight, date, polling interval, and current status. Press `Ctrl-C` to stop monitoring.

## Run

Start an interactive session and choose whether to search by flight number or destination city:

```sh
cargo run --release
```

Or pass the flight number directly:

```sh
cargo run --release -- --flight LG5435
```

Search departures for the selected date by destination city and choose a flight from the table:

```sh
cargo run --release -- --city Paris
```

City search uses destination names from the Luxair departures response. Partial names work too, so `Milan` can show both Milan airports. The interactive prompt lists destinations available for the selected date.

Close flight suggestions require confirmation. Use `--yes` to accept the best suggestion automatically. When multiple suggestions have the same score, the interactive prompt lets you choose one. City search displays matching departures in a table; choose a row to start monitoring. With `--yes`, it selects the first city result.

## Options

```text
luxair-monitor [FLIGHT] [OPTIONS]

-f, --flight <FLIGHT>       Flight number, for example LG1234
-c, --city <CITY>           Find departures by destination city
-d, --date <YYYY-MM-DD>     Date to monitor; defaults to Luxembourg local date
-i, --interval <SECONDS>    Polling interval; defaults to 60 seconds
-1, --once                  Check once and exit
-y, --yes                   Auto-select the best match or first city result
    --no-notify             Disable system notifications
    --no-initial-alert      Skip the notification on the first recorded time
-h, --help                  Show usage
```

For example, check one flight once without sending a notification:

```sh
cargo run --release -- --flight LG5435 --once --no-notify
```

The monitor retries temporary request failures with increasing delays, up to five minutes. Request timeouts are set to 15 seconds. System notifications use `osascript` on macOS and `notify-send` on Linux.

Departure snapshots are stored under the operating system's application state directory, with separate state for each flight and date. On macOS this is `~/Library/Application Support/luxair-monitor`.

The first check for a flight and date records a baseline and sends an initial notification by default. Use `--no-initial-alert` to suppress it. Older state files from earlier versions are left in place; the new date-aware storage starts with a fresh baseline.
