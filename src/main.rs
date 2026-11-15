const ENDPOINT: &str = "https://api.luxair.lu/luxair/flights/departures";
const DEFAULT_INTERVAL_SECS: u64 = 60;
const REQUEST_TIMEOUT_SECS: u64 = 15;
const MAX_RETRY_SECS: u64 = 300;
const HEADERS: [(&str, &str); 1] = [("Accept-Language", "fr")];

use chrono::{NaiveDate, Utc};
use chrono_tz::Europe::Luxembourg;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::error::Error;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::Duration;

type AppResult<T> = Result<T, Box<dyn Error>>;

#[derive(Clone, Debug)]
struct FlightCandidate {
    flight_number: String,
    estimated_departure: Option<String>,
    scheduled_departure: Option<String>,
    destination: String,
    airport_code: String,
    status: String,
    distance: usize,
}

enum FlightLookup {
    Exact(FlightCandidate),
    Suggested(Vec<FlightCandidate>),
    NotFound,
}

struct Config {
    flight_number: Option<String>,
    city: Option<String>,
    date: Option<NaiveDate>,
    interval_secs: u64,
    once: bool,
    auto_accept_suggestions: bool,
    notifications: bool,
    initial_notification: bool,
}

struct PollResult {
    flight_number: String,
    status: String,
}

fn normalize_flight_number(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .map(|character| character.to_ascii_uppercase())
        .collect()
}

fn validate_flight_number(value: &str) -> Result<String, String> {
    let normalized = normalize_flight_number(value);
    let prefix = airline_prefix(&normalized);

    if prefix.len() < 2 || prefix.len() > 3 {
        return Err(
            "Enter a flight number with a two- or three-letter airline code, such as LG1234."
                .to_string(),
        );
    }

    let suffix = &normalized[prefix.len()..];
    let digit_count = suffix
        .bytes()
        .take_while(|character| character.is_ascii_digit())
        .count();

    if digit_count == 0
        || !suffix[digit_count..]
            .bytes()
            .all(|character| character.is_ascii_alphabetic())
    {
        return Err(
            "The flight number must contain digits after its airline code, for example LG1234."
                .to_string(),
        );
    }

    Ok(normalized)
}

fn airline_prefix(flight_number: &str) -> &str {
    let prefix_length = flight_number
        .bytes()
        .take_while(|character| character.is_ascii_alphabetic())
        .count();

    &flight_number[..prefix_length]
}

fn numeric_part(flight_number: &str) -> Option<u64> {
    let digits: String = flight_number
        .chars()
        .filter(|character| character.is_ascii_digit())
        .collect();

    digits.parse().ok()
}

// Damerau-Levenshtein also handles accidentally swapped characters.
fn edit_distance(left: &str, right: &str) -> usize {
    let left = left.as_bytes();
    let right = right.as_bytes();

    let mut distances = vec![vec![0; right.len() + 1]; left.len() + 1];

    for (index, row) in distances.iter_mut().enumerate() {
        row[0] = index;
    }

    for (index, distance) in distances[0].iter_mut().enumerate() {
        *distance = index;
    }

    for i in 1..=left.len() {
        for j in 1..=right.len() {
            let substitution_cost = usize::from(left[i - 1] != right[j - 1]);

            distances[i][j] = (distances[i - 1][j] + 1)
                .min(distances[i][j - 1] + 1)
                .min(distances[i - 1][j - 1] + substitution_cost);

            // Handle adjacent transpositions, e.g. 1234 -> 1243.
            if i > 1 && j > 1 && left[i - 1] == right[j - 2] && left[i - 2] == right[j - 1] {
                distances[i][j] = distances[i][j].min(distances[i - 2][j - 2] + 1);
            }
        }
    }

    distances[left.len()][right.len()]
}

fn departure_time(departure: &Value) -> Option<String> {
    departure["estimatedDeparture"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn normalize_city(value: &str) -> String {
    value
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|character| character.is_alphanumeric())
        .collect()
}

fn candidate_from_departure(departure: &Value) -> Option<FlightCandidate> {
    let flight_number = departure["flightNumber"].as_str()?.to_string();
    let arrival_airport = &departure["arrivalAirport"];
    let airport_code = arrival_airport["code"]
        .as_str()
        .unwrap_or("---")
        .to_ascii_uppercase();
    Some(FlightCandidate {
        flight_number,
        estimated_departure: departure_time(departure),
        scheduled_departure: departure["scheduledDeparture"].as_str().map(str::to_string),
        destination: arrival_airport["name"]
            .as_str()
            .unwrap_or("Unknown")
            .to_string(),
        airport_code,
        status: departure["flightStatus"]
            .as_str()
            .unwrap_or("Unknown")
            .to_string(),
        distance: 0,
    })
}

fn departures_from_json(json_text: &str) -> AppResult<Vec<FlightCandidate>> {
    let json: Value = serde_json::from_str(json_text)?;
    let departures = json
        .get("departures")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Luxair response did not contain a departures array",
            )
        })?;

    Ok(departures
        .iter()
        .filter_map(candidate_from_departure)
        .collect())
}

fn city_departures(json_text: &str, requested_city: &str) -> AppResult<Vec<FlightCandidate>> {
    let requested_city = normalize_city(requested_city);
    if requested_city.is_empty() {
        return Err(
            io::Error::new(io::ErrorKind::InvalidInput, "enter a destination city name").into(),
        );
    }
    let mut candidates: Vec<_> = departures_from_json(json_text)?
        .into_iter()
        .filter(|candidate| normalize_city(&candidate.destination).contains(&requested_city))
        .collect();
    candidates.sort_by(|left, right| {
        (&left.scheduled_departure, &left.flight_number)
            .cmp(&(&right.scheduled_departure, &right.flight_number))
    });
    Ok(candidates)
}

fn available_cities(json_text: &str) -> AppResult<Vec<String>> {
    let mut cities = BTreeMap::new();
    for candidate in departures_from_json(json_text)? {
        cities
            .entry(normalize_city(&candidate.destination))
            .or_insert(candidate.destination);
    }
    Ok(cities.into_values().collect())
}

fn flight_smart_checker(json_text: &str, requested_flight: &str) -> AppResult<FlightLookup> {
    let departures = departures_from_json(json_text)?;

    let requested = normalize_flight_number(requested_flight);
    let requested_prefix = airline_prefix(&requested);
    let requested_number = numeric_part(&requested);
    // distance, : difference, flight number, departure time
    let mut possible_matches: Vec<(usize, u64, FlightCandidate)> = Vec::new();

    for candidate in departures {
        let normalized = normalize_flight_number(&candidate.flight_number);

        if normalized == requested {
            return Ok(FlightLookup::Exact(candidate));
        }

        // Numeric-only requests never produce cross-airline suggestions.
        if requested_prefix.is_empty() || airline_prefix(&normalized) != requested_prefix {
            continue;
        }

        let distance = edit_distance(&requested, &normalized);
        let number_difference = match (requested_number, numeric_part(&normalized)) {
            (Some(left), Some(right)) => left.abs_diff(right),
            _ => u64::MAX,
        };

        possible_matches.push((
            distance,
            number_difference,
            FlightCandidate {
                distance,
                ..candidate
            },
        ));
    }

    possible_matches.sort_by(|left, right| {
        (left.0, left.1, &left.2.flight_number).cmp(&(right.0, right.1, &right.2.flight_number))
    });

    let maximum_distance = if requested.len() <= 4 { 1 } else { 2 };
    let Some((best_distance, best_number_difference)) = possible_matches
        .first()
        .map(|(distance, number_difference, _)| (*distance, *number_difference))
    else {
        return Ok(FlightLookup::NotFound);
    };

    if best_distance > maximum_distance {
        return Ok(FlightLookup::NotFound);
    }

    // Preserve every equally ranked candidate so the UI can ask the user.
    let suggestions = possible_matches
        .into_iter()
        .take_while(|(distance, number_difference, _)| {
            *distance == best_distance && *number_difference == best_number_difference
        })
        .take(5)
        .map(|(_, _, candidate)| candidate)
        .collect();

    Ok(FlightLookup::Suggested(suggestions))
}

fn luxembourg_today() -> NaiveDate {
    Utc::now().with_timezone(&Luxembourg).date_naive()
}

fn requested_date(config: &Config) -> NaiveDate {
    config.date.unwrap_or_else(luxembourg_today)
}

fn state_root() -> PathBuf {
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("luxair-monitor");
    }

    #[cfg(target_os = "windows")]
    if let Some(app_data) = std::env::var_os("APPDATA") {
        return PathBuf::from(app_data).join("luxair-monitor");
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(state_home) = std::env::var_os("XDG_STATE_HOME") {
            return PathBuf::from(state_home).join("luxair-monitor");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join(".local")
                .join("state")
                .join("luxair-monitor");
        }
    }

    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".luxair-monitor")
}

fn get_state_file_path(flight_number: &str, date: &str) -> PathBuf {
    state_root().join(format!(
        "{}-{}.json",
        normalize_flight_number(flight_number),
        date
    ))
}

fn read_last_departure_time(flight_number: &str, date: &str) -> io::Result<Option<String>> {
    let path = get_state_file_path(flight_number, date);
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };

    let value: Value = serde_json::from_str(&contents).map_err(io::Error::other)?;
    let normalized_flight = normalize_flight_number(flight_number);
    if value["flight_number"].as_str() != Some(normalized_flight.as_str())
        || value["date"].as_str() != Some(date)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "saved state does not match this flight and date",
        ));
    }

    Ok(value["estimated_departure"].as_str().map(str::to_string))
}

fn write_departure_time(
    flight_number: &str,
    date: &str,
    estimated_departure: &str,
) -> io::Result<()> {
    let path = get_state_file_path(flight_number, date);
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "state path has no parent"))?;
    fs::create_dir_all(parent)?;

    let value = json!({
        "flight_number": normalize_flight_number(flight_number),
        "date": date,
        "estimated_departure": estimated_departure,
    });
    let mut temporary_path = path.clone();
    temporary_path.set_extension(format!("json.tmp.{}", std::process::id()));
    fs::write(&temporary_path, serde_json::to_vec_pretty(&value)?)?;
    if let Err(error) = fs::rename(&temporary_path, &path) {
        let _ = fs::remove_file(&temporary_path);
        return Err(error);
    }

    Ok(())
}

fn send_system_notification(message: &str) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    let output = Command::new("osascript")
        .arg("-e")
        .arg(
            "on run argv\n    display notification (item 1 of argv) with title \"Luxair Alert\"\nend run",
        )
        .arg(message)
        .output()?;

    #[cfg(target_os = "linux")]
    let output = Command::new("notify-send")
        .arg("Luxair Alert")
        .arg(message)
        .output()?;

    #[cfg(target_os = "windows")]
    let output = {
        let _ = message;
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "system notifications are not implemented on Windows",
        ));
    };

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let output = {
        let _ = message;
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "system notifications are not supported on this platform",
        ));
    };

    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ))
    }
}

fn notify_if_enabled(config: &Config, message: &str) -> Option<String> {
    if !config.notifications {
        return None;
    }

    send_system_notification(message)
        .err()
        .map(|error| format!(" (notification failed: {error})"))
}

fn choose_suggestion(
    candidates: &[FlightCandidate],
    auto_accept: bool,
) -> AppResult<Option<FlightCandidate>> {
    if candidates.is_empty() {
        return Ok(None);
    }

    println!("\nThe requested flight was not found. Close matches:");
    for (index, candidate) in candidates.iter().enumerate() {
        let departure = candidate
            .estimated_departure
            .as_deref()
            .unwrap_or("departure time unavailable");
        println!(
            "  {}. {} — {} (match distance {})",
            index + 1,
            candidate.flight_number,
            departure,
            candidate.distance
        );
    }

    if auto_accept {
        println!(
            "Automatically selecting {} (--yes).",
            candidates[0].flight_number
        );
        return Ok(Some(candidates[0].clone()));
    }

    if !io::stdin().is_terminal() {
        println!("Suggestion skipped because stdin is not interactive; use --yes to accept it.");
        return Ok(None);
    }

    if candidates.len() == 1 {
        print!("Monitor {}? [y/N]: ", candidates[0].flight_number);
        io::stdout().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            return Ok(Some(candidates[0].clone()));
        }
        return Ok(None);
    }

    print!("Choose a flight number to monitor, or press Enter to skip: ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    let answer = answer.trim();
    if answer.is_empty() {
        return Ok(None);
    }

    let selected_index = answer.parse::<usize>().ok().and_then(|number| {
        number
            .checked_sub(1)
            .filter(|index| *index < candidates.len())
    });
    Ok(selected_index.map(|index| candidates[index].clone()))
}

fn fetch_departures(client: &reqwest::blocking::Client, date: &str) -> AppResult<String> {
    let mut request = client.get(format!("{ENDPOINT}?date={date}"));
    for (name, value) in HEADERS {
        request = request.header(name, value);
    }

    request
        .send()
        .map_err(|error| io::Error::other(format!("Luxair request failed: {error}")))?
        .error_for_status()
        .map_err(|error| io::Error::other(format!("Luxair returned an error: {error}")))?
        .text()
        .map_err(|error| io::Error::other(format!("Could not read Luxair response: {error}")))
        .map_err(Into::into)
}

fn select_city_flight(response: &str, city: &str, auto_accept: bool) -> AppResult<String> {
    let candidates = city_departures(response, city)?;
    if candidates.is_empty() {
        let cities = available_cities(response)?.join(", ");
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("No flights found for {city}. Cities on this date: {cities}"),
        )
        .into());
    }

    println!("\nFlights to {city}:");
    print_departure_choices(&candidates);

    if candidates.len() == 1 {
        println!(
            "Only one flight matches {city}; monitoring {}.",
            candidates[0].flight_number
        );
        return Ok(candidates[0].flight_number.clone());
    }

    if auto_accept {
        println!("Selecting the first departure (--yes).");
        return Ok(candidates[0].flight_number.clone());
    }

    if !io::stdin().is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "multiple flights match this city; run interactively or use --yes",
        )
        .into());
    }

    print!("Choose a row number from the table: ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    let selected = answer
        .trim()
        .parse::<usize>()
        .ok()
        .and_then(|number| number.checked_sub(1))
        .filter(|index| *index < candidates.len())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid flight selection"))?;
    Ok(candidates[selected].flight_number.clone())
}

fn poll_once(
    client: &reqwest::blocking::Client,
    requested_flight: &str,
    date: &str,
    config: &Config,
    ignored_suggestions: &mut HashSet<String>,
) -> AppResult<PollResult> {
    let response_text = fetch_departures(client, date)?;
    let lookup = flight_smart_checker(&response_text, requested_flight)?;
    let candidate = match lookup {
        FlightLookup::Exact(candidate) => candidate,
        FlightLookup::Suggested(candidates) => {
            let suggestion_key = format!(
                "{}:{}",
                normalize_flight_number(requested_flight),
                candidates
                    .iter()
                    .map(|candidate| normalize_flight_number(&candidate.flight_number))
                    .collect::<Vec<_>>()
                    .join(",")
            );
            if ignored_suggestions.contains(&suggestion_key) {
                return Ok(PollResult {
                    flight_number: requested_flight.to_string(),
                    status: "Suggestion already skipped; waiting for an exact match.".to_string(),
                });
            }
            let Some(candidate) = choose_suggestion(&candidates, config.auto_accept_suggestions)?
            else {
                ignored_suggestions.insert(suggestion_key);
                return Ok(PollResult {
                    flight_number: requested_flight.to_string(),
                    status: "Waiting for an exact match; suggestion was skipped.".to_string(),
                });
            };
            candidate
        }
        FlightLookup::NotFound => {
            return Ok(PollResult {
                flight_number: requested_flight.to_string(),
                status: format!("Flight {requested_flight} was not found in today's departures."),
            });
        }
    };

    let Some(estimated_departure) = candidate.estimated_departure.as_deref() else {
        return Ok(PollResult {
            flight_number: candidate.flight_number,
            status: "Flight found; estimated departure time is not available yet.".to_string(),
        });
    };

    let previous = read_last_departure_time(&candidate.flight_number, date)?;
    let (status, notification) = match previous.as_deref() {
        Some(previous) if previous == estimated_departure => (
            format!("No change. Estimated departure: {estimated_departure}."),
            None,
        ),
        Some(previous) => (
            format!("Departure changed from {previous} to {estimated_departure}."),
            Some(format!(
                "Flight {} departure changed: {} → {}",
                candidate.flight_number, previous, estimated_departure
            )),
        ),
        None => (
            format!("Initial departure time recorded: {estimated_departure}."),
            config.initial_notification.then(|| {
                format!(
                    "Flight {} departure time: {}",
                    candidate.flight_number, estimated_departure
                )
            }),
        ),
    };

    write_departure_time(&candidate.flight_number, date, estimated_departure)?;
    let status = match notification {
        Some(notification) => {
            format!(
                "{status}{}",
                notify_if_enabled(config, &notification).unwrap_or_default()
            )
        }
        None => status,
    };

    Ok(PollResult {
        flight_number: candidate.flight_number,
        status,
    })
}

fn ascii_cell(value: &str, width: usize) -> String {
    let ascii: String = value
        .chars()
        .map(|character| {
            if character.is_ascii_graphic() && character != '|' {
                character
            } else if character.is_whitespace() {
                ' '
            } else {
                '?'
            }
        })
        .collect();
    let cell = if ascii.len() > width {
        let mut shortened: String = ascii.chars().take(width.saturating_sub(1)).collect();
        if width > 0 {
            shortened.push('~');
        }
        shortened
    } else {
        ascii
    };
    format!("{cell:<width$}")
}

fn wrap_ascii_cell(value: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![String::new()];
    }

    let ascii: String = value
        .chars()
        .map(|character| {
            if character.is_ascii_graphic() && character != '|' {
                character
            } else if character.is_whitespace() {
                ' '
            } else {
                '?'
            }
        })
        .collect();
    let mut lines = Vec::new();
    let mut current = String::new();

    for word in ascii.split_whitespace() {
        if word.len() > width {
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
            }
            let mut remaining = word;
            while remaining.len() > width {
                lines.push(remaining[..width].to_string());
                remaining = &remaining[width..];
            }
            current.push_str(remaining);
        } else if current.is_empty() {
            current.push_str(word);
        } else if current.len() + 1 + word.len() <= width {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(std::mem::take(&mut current));
            current.push_str(word);
        }
    }

    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

fn print_ascii_table(headers: &[&str], rows: &[Vec<String>], widths: &[usize]) {
    let border = format!(
        "+{}+",
        widths
            .iter()
            .map(|width| "-".repeat(width + 2))
            .collect::<Vec<_>>()
            .join("+")
    );
    let print_row = |cells: &[String]| {
        let wrapped: Vec<Vec<String>> = widths
            .iter()
            .enumerate()
            .map(|(index, width)| {
                wrap_ascii_cell(cells.get(index).map(String::as_str).unwrap_or(""), *width)
            })
            .collect();
        let line_count = wrapped.iter().map(Vec::len).max().unwrap_or(1);
        for line_index in 0..line_count {
            print!("|");
            for (index, width) in widths.iter().enumerate() {
                let value = wrapped[index]
                    .get(line_index)
                    .map(String::as_str)
                    .unwrap_or("");
                print!(" {} |", ascii_cell(value, *width));
            }
            println!();
        }
    };

    println!("{border}");
    print_row(
        &headers
            .iter()
            .map(|value| value.to_string())
            .collect::<Vec<_>>(),
    );
    println!("{border}");
    for row in rows {
        print_row(row);
    }
    println!("{border}");
}

fn render_dashboard(flight_number: &str, date: &str, interval_secs: u64, status: &str) {
    if io::stdout().is_terminal() {
        print!("\x1b[2J\x1b[H");
    }

    println!("LUXAIR FLIGHT MONITOR");
    let rows = vec![
        vec!["Flight".to_string(), flight_number.to_string()],
        vec!["Date".to_string(), date.to_string()],
        vec![
            "Polling".to_string(),
            format!("every {interval_secs} seconds"),
        ],
        vec!["Status".to_string(), status.to_string()],
    ];
    print_ascii_table(&["Field", "Value"], &rows, &[12, 60]);
    println!("Press Ctrl-C to stop.\n");
    let _ = io::stdout().flush();
}

fn print_departure_choices(candidates: &[FlightCandidate]) {
    let rows: Vec<Vec<String>> = candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            vec![
                (index + 1).to_string(),
                candidate.flight_number.clone(),
                format!("{} ({})", candidate.destination, candidate.airport_code),
                format!(
                    "{} / {}",
                    candidate.estimated_departure.as_deref().unwrap_or("--:--"),
                    candidate.scheduled_departure.as_deref().unwrap_or("--:--")
                ),
                candidate.status.clone(),
            ]
        })
        .collect();
    print_ascii_table(
        &["#", "Flight", "Destination", "Est/Sched", "Status"],
        &rows,
        &[3, 10, 24, 13, 10],
    );
}

fn print_help() {
    println!(
        r#"Luxair Monitor
Monitor a departure and notify you when its estimated time changes.

USAGE:
  luxair-monitor [FLIGHT] [OPTIONS]

OPTIONS:
  -f, --flight <FLIGHT>       Flight number, for example LG1234
  -c, --city <CITY>           Find by destination city
  -d, --date <YYYY-MM-DD>     Date to monitor (defaults to Luxembourg local date)
  -i, --interval <SECONDS>    Polling interval (default: 60)
  -1, --once                  Check once and exit
  -y, --yes                   Auto-select the best match or first city result
      --no-notify             Disable system notifications
      --no-initial-alert      Do not notify for the first recorded time
  -h, --help                  Show this help"#
    );
}

fn parse_args(arguments: impl IntoIterator<Item = String>) -> Result<Config, String> {
    let mut config = Config {
        flight_number: None,
        city: None,
        date: None,
        interval_secs: DEFAULT_INTERVAL_SECS,
        once: false,
        auto_accept_suggestions: false,
        notifications: true,
        initial_notification: true,
    };
    let mut arguments = arguments.into_iter();

    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "-f" | "--flight" => {
                config.flight_number = Some(
                    arguments
                        .next()
                        .ok_or_else(|| format!("{argument} requires a value"))?,
                );
            }
            "-c" | "--city" => {
                config.city = Some(
                    arguments
                        .next()
                        .ok_or_else(|| format!("{argument} requires a value"))?,
                );
            }
            "-d" | "--date" => {
                let value = arguments
                    .next()
                    .ok_or_else(|| format!("{argument} requires a value"))?;
                config.date = Some(
                    NaiveDate::parse_from_str(&value, "%Y-%m-%d")
                        .map_err(|_| format!("invalid date '{value}'; use YYYY-MM-DD"))?,
                );
            }
            "-i" | "--interval" => {
                let value = arguments
                    .next()
                    .ok_or_else(|| format!("{argument} requires a value"))?;
                config.interval_secs = value
                    .parse::<u64>()
                    .map_err(|_| "interval must be a positive number of seconds".to_string())?;
                if config.interval_secs == 0 {
                    return Err("interval must be greater than zero".to_string());
                }
            }
            "-1" | "--once" => config.once = true,
            "-y" | "--yes" => config.auto_accept_suggestions = true,
            "--no-notify" => config.notifications = false,
            "--no-initial-alert" => config.initial_notification = false,
            value if value.starts_with('-') => {
                return Err(format!("unknown option '{value}'"));
            }
            value if config.flight_number.is_none() => {
                config.flight_number = Some(value.to_string());
            }
            value => return Err(format!("unexpected argument '{value}'")),
        }
    }

    if config.flight_number.is_some() && config.city.is_some() {
        return Err("choose either --flight or --city".to_string());
    }

    Ok(config)
}

fn read_flight_number(configured: Option<String>) -> AppResult<String> {
    let raw = match configured {
        Some(value) => value,
        None => {
            if !io::stdin().is_terminal() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "provide a flight number with --flight when stdin is not interactive",
                )
                .into());
            }
            print!("Flight number (e.g. LG1234): ");
            io::stdout().flush()?;
            let mut value = String::new();
            io::stdin().read_line(&mut value)?;
            value
        }
    };

    validate_flight_number(&raw)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error).into())
}

fn read_destination_city() -> AppResult<String> {
    if !io::stdin().is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "provide a destination with --city when stdin is not interactive",
        )
        .into());
    }

    print!("Destination city (e.g. Paris): ");
    io::stdout().flush()?;
    let mut city = String::new();
    io::stdin().read_line(&mut city)?;
    let city = city.trim();
    if city.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a destination city is required",
        )
        .into());
    }
    Ok(city.to_string())
}

fn initial_flight(
    config: &Config,
    client: &reqwest::blocking::Client,
    date: &str,
) -> AppResult<String> {
    if let Some(flight_number) = &config.flight_number {
        return validate_flight_number(flight_number)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error).into());
    }

    let city = if let Some(city) = &config.city {
        city.clone()
    } else {
        if !io::stdin().is_terminal() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "provide --flight or --city when stdin is not interactive",
            )
            .into());
        }

        print!("Find your flight by [1] flight number or [2] destination city? [1]: ");
        io::stdout().flush()?;
        let mut choice = String::new();
        io::stdin().read_line(&mut choice)?;
        if choice.trim() != "2" {
            return read_flight_number(None);
        }
        read_destination_city()?
    };

    let response = fetch_departures(client, date)?;
    if config.city.is_none() {
        let cities = available_cities(&response)?;
        if !cities.is_empty() {
            println!("Cities on this date: {}", cities.join(", "));
        }
    }
    select_city_flight(&response, &city, config.auto_accept_suggestions)
}

fn run() -> AppResult<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if arguments
        .iter()
        .any(|argument| argument == "--help" || argument == "-h")
    {
        print_help();
        return Ok(());
    }

    let config = parse_args(arguments).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{error}\nRun with --help for usage."),
        )
    })?;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
        .build()?;
    let initial_date = requested_date(&config).format("%Y-%m-%d").to_string();
    let mut flight_number = initial_flight(&config, &client, &initial_date)?;
    let mut retry_delay = config.interval_secs.min(MAX_RETRY_SECS);
    let mut ignored_suggestions = HashSet::new();

    loop {
        let date = requested_date(&config).format("%Y-%m-%d").to_string();
        let mut wait_seconds = config.interval_secs;
        render_dashboard(
            &flight_number,
            &date,
            config.interval_secs,
            "Checking Luxair departures...",
        );

        match poll_once(
            &client,
            &flight_number,
            &date,
            &config,
            &mut ignored_suggestions,
        ) {
            Ok(result) => {
                flight_number = result.flight_number;
                render_dashboard(&flight_number, &date, config.interval_secs, &result.status);
                retry_delay = config.interval_secs.min(MAX_RETRY_SECS);
            }
            Err(error) => {
                let status = format!("Error: {error}");
                render_dashboard(&flight_number, &date, config.interval_secs, &status);
                if config.once {
                    return Err(error);
                }
                wait_seconds = retry_delay;
                retry_delay = retry_delay.saturating_mul(2).min(MAX_RETRY_SECS);
                println!("Retrying in {wait_seconds} seconds.");
            }
        }

        if config.once {
            return Ok(());
        }

        thread::sleep(Duration::from_secs(wait_seconds));
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("Error: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_flight_numbers() {
        assert_eq!(normalize_flight_number("lg-5435"), "LG5435");
        assert_eq!(validate_flight_number("LG 5435").unwrap(), "LG5435");
    }

    #[test]
    fn rejects_punctuation_only_and_numeric_only_inputs() {
        assert!(validate_flight_number("---").is_err());
        assert!(validate_flight_number("5435").is_err());
    }

    #[test]
    fn finds_exact_flight_without_requiring_departure_time() {
        let response = r#"{"departures":[{"flightNumber":"LG 5435"}]}"#;
        match flight_smart_checker(response, "lg-5435").unwrap() {
            FlightLookup::Exact(candidate) => {
                assert_eq!(candidate.flight_number, "LG 5435");
                assert_eq!(candidate.estimated_departure, None);
            }
            _ => panic!("expected exact flight"),
        }
    }

    #[test]
    fn returns_all_equally_ranked_suggestions() {
        let response = r#"{"departures":[
            {"flightNumber":"LG1431","estimatedDeparture":"12:00"},
            {"flightNumber":"LG1433","estimatedDeparture":"13:00"},
            {"flightNumber":"FR1432","estimatedDeparture":"14:00"}
        ]}"#;
        match flight_smart_checker(response, "LG1432").unwrap() {
            FlightLookup::Suggested(candidates) => {
                assert_eq!(candidates.len(), 2);
                assert!(candidates.iter().all(|candidate| candidate.distance == 1));
            }
            _ => panic!("expected tied suggestions"),
        }
    }

    #[test]
    fn rejects_an_unexpected_response_shape() {
        assert!(flight_smart_checker("{}", "LG5435").is_err());
    }

    #[test]
    fn finds_flights_by_destination_city() {
        let response = r#"{"departures":[
            {"flightNumber":"LG-0707","arrivalAirport":{"code":"LPA","name":"Gran Canaria"},"scheduledDeparture":"06:00","estimatedDeparture":"06:15","flightStatus":"Expected"},
            {"flightNumber":"LG-9513","arrivalAirport":{"code":"HAM","name":"Hamburg"},"scheduledDeparture":"19:30","estimatedDeparture":"19:30","flightStatus":"Expected"},
            {"flightNumber":"LG-6995","arrivalAirport":{"code":"MXP","name":"Milan - Malpensa"},"scheduledDeparture":"14:40","estimatedDeparture":"14:40","flightStatus":"Expected"},
            {"flightNumber":"LG-6495","arrivalAirport":{"code":"LIN","name":"Milan - Linate"},"scheduledDeparture":"18:40","estimatedDeparture":"18:40","flightStatus":"Expected"}
        ]}"#;
        let matches = city_departures(response, "gran canaria").unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].flight_number, "LG-0707");
        let milan_matches = city_departures(response, "Milan").unwrap();
        assert_eq!(milan_matches.len(), 2);
        assert_eq!(available_cities(response).unwrap().len(), 4);
    }

    #[test]
    fn ascii_table_cells_keep_fixed_width_and_remove_pipe_characters() {
        let cell = ascii_cell("Departure | changed — now", 16);
        assert_eq!(cell.len(), 16);
        assert!(cell.is_ascii());
        assert!(!cell.contains('|'));
    }

    #[test]
    fn ascii_table_wraps_long_status_without_exceeding_column_width() {
        let lines = wrap_ascii_cell(
            "Departure changed from 07:00 to 08:30 notification unavailable",
            20,
        );
        assert!(lines.len() > 1);
        assert!(lines.iter().all(|line| line.len() <= 20));
    }

    #[test]
    fn city_lookup_ignores_case_and_punctuation() {
        assert_eq!(normalize_city("Milan - Malpensa"), "milanmalpensa");
        assert_eq!(normalize_city("MILAN"), "milan");
    }

    #[test]
    fn transpositions_count_as_one_edit() {
        assert_eq!(edit_distance("LG5435", "LG5453"), 1);
    }
}
