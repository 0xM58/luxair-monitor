const ENDPOINT: &str =
    "https://api.luxair.lu/luxair/flights/departures?date=";

const HEADERS: [(&str, &str); 1] = [("Accept-Language", "fr")];
const SLEEPER: u64 = 30;

use std::fs;
use std::io::stdin;
use std::process::Command;
use std::thread;
use std::time::Duration;

enum FlightLookup {
    Exact {
        flight_number: String,
        estimated_departure: String,
    },
    Suggested {
        flight_number: String,
        estimated_departure: String,
        distance: usize,
    },
    NotFound,
}

fn normalize_flight_number(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .map(|character| character.to_ascii_uppercase())
        .collect()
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

    let mut distances =
        vec![vec![0; right.len() + 1]; left.len() + 1];

    for (index, row) in distances.iter_mut().enumerate() {
        row[0] = index;
    }

    for index in 0..=right.len() {
        distances[0][index] = index;
    }

    for i in 1..=left.len() {
        for j in 1..=right.len() {
            let substitution_cost =
                usize::from(left[i - 1] != right[j - 1]);

            distances[i][j] = (distances[i - 1][j] + 1)
                .min(distances[i][j - 1] + 1)
                .min(
                    distances[i - 1][j - 1]
                        + substitution_cost,
                );

            // Handle adjacent transpositions, e.g. 1234 -> 1243.
            if i > 1
                && j > 1
                && left[i - 1] == right[j - 2]
                && left[i - 2] == right[j - 1]
            {
                distances[i][j] =
                    distances[i][j].min(distances[i - 2][j - 2] + 1);
            }
        }
    }

    distances[left.len()][right.len()]
}

fn flight_smart_checker(
    json: &str,
    requested_flight: &str,
) -> FlightLookup {
    let json: serde_json::Value =
        serde_json::from_str(json).expect("Failed to parse JSON");

    let departures = json["departures"]
        .as_array()
        .expect("Failed to get departures array");

    let requested = normalize_flight_number(requested_flight);
    let requested_prefix = airline_prefix(&requested);
    let requested_number = numeric_part(&requested);

    // distance, numeric difference, flight number, departure time
    let mut best_match: Option<(usize, u64, String, String)> = None;

    for departure in departures {
        let Some(flight_number) =
            departure["flightNumber"].as_str()
        else {
            continue;
        };

        let normalized = normalize_flight_number(flight_number);

        let estimated_departure = departure["estimatedDeparture"]
            .as_str()
            .unwrap_or("Not available")
            .to_string();

        if normalized == requested {
            return FlightLookup::Exact {
                flight_number: flight_number.to_string(),
                estimated_departure,
            };
        }

        // Do not suggest a flight from another airline.
        if !requested_prefix.is_empty()
            && airline_prefix(&normalized) != requested_prefix
        {
            continue;
        }

        let distance = edit_distance(&requested, &normalized);

        let number_difference =
            match (requested_number, numeric_part(&normalized)) {
                (Some(left), Some(right)) => left.abs_diff(right),
                _ => u64::MAX,
            };

        let should_replace = match &best_match {
            None => true,
            Some((best_distance, best_number_difference, _, _)) => {
                (distance, number_difference)
                    < (*best_distance, *best_number_difference)
            }
        };

        if should_replace {
            best_match = Some((
                distance,
                number_difference,
                flight_number.to_string(),
                estimated_departure,
            ));
        }
    }

    // LG-1432 and LG-1443 have a distance of 2.
    let maximum_distance = if requested.len() <= 4 { 1 } else { 2 };

    match best_match {
        Some((distance, _, flight_number, estimated_departure))
            if distance <= maximum_distance =>
        {
            FlightLookup::Suggested {
                flight_number,
                estimated_departure,
                distance,
            }
        }
        _ => FlightLookup::NotFound,
    }
}

fn get_current_date() -> String {
    chrono::Utc::now().format("%Y-%m-%d").to_string()
}

fn get_state_file_path(flight_number: &str) -> String {
    format!(
        ".luxair_alert_{}.state",
        normalize_flight_number(flight_number)
    )
}

fn read_last_departure_time(
    flight_number: &str,
) -> Option<String> {
    fs::read_to_string(get_state_file_path(flight_number)).ok()
}

fn write_departure_time(
    flight_number: &str,
    departure_time: &str,
) {
    fs::write(
        get_state_file_path(flight_number),
        departure_time,
    )
    .expect("Failed to write state file");
}

fn send_macos_notification(message: &str) {
    let escaped_message = message
        .replace('\\', "\\\\")
        .replace('"', "\\\"");

    let script = format!(
        "display notification \"{}\" with title \"Luxair Alert\"",
        escaped_message
    );

    Command::new("osascript")
        .arg("-e")
        .arg(script)
        .output()
        .expect("Failed to send notification");
}

fn send_departure_notification(
    flight_number: &str,
    estimated_departure: &str,
) {
    send_macos_notification(&format!(
        "Flight {} departure time: {}",
        flight_number, estimated_departure
    ));
}

fn main() {
    println!("Current date: {}", get_current_date());
    println!("Enter your flight number:");

    let mut input = String::new();

    stdin()
        .read_line(&mut input)
        .expect("Failed to read flight number");

    let mut flight_number = input.trim().to_string();

    if flight_number.is_empty() {
        eprintln!("A flight number is required.");
        return;
    }

    let client = reqwest::blocking::Client::new();

    loop {
        let mut request = client.get(format!(
            "{}{}",
            ENDPOINT,
            get_current_date()
        ));

        for (name, value) in HEADERS {
            request = request.header(name, value);
        }

        let response_text = request
            .send()
            .expect("Failed to send request")
            .error_for_status()
            .expect("Luxair API returned an error")
            .text()
            .expect("Failed to read response text");

        let lookup =
            flight_smart_checker(&response_text, &flight_number);

        let (resolved_flight, estimated_departure) = match lookup {
            FlightLookup::Exact {
                flight_number,
                estimated_departure,
            } => (flight_number, estimated_departure),

            FlightLookup::Suggested {
                flight_number: suggested,
                estimated_departure,
                distance,
            } => {
                let message = format!(
                    "Flight {} was not found. Maybe you meant {}?",
                    flight_number, suggested
                );

                println!("{} Match distance: {}", message, distance);
                send_macos_notification(&message);

                // Continue monitoring the suggested flight.
                (suggested, estimated_departure)
            }

            FlightLookup::NotFound => {
                println!(
                    "Flight {} was not found, and no close match exists.",
                    flight_number
                );

                thread::sleep(Duration::from_secs(SLEEPER));
                continue;
            }
        };

        flight_number = resolved_flight;

        println!(
            "Estimated departure time for {}: {}",
            flight_number, estimated_departure
        );

        if let Some(previous) =
            read_last_departure_time(&flight_number)
        {
            if previous != estimated_departure {
                println!("Departure time has changed!");

                send_departure_notification(
                    &flight_number,
                    &estimated_departure,
                );
            }
        } else {
            println!("First check—storing departure time");

            send_departure_notification(
                &flight_number,
                &estimated_departure,
            );
        }

        write_departure_time(
            &flight_number,
            &estimated_departure,
        );

        println!(
            "Waiting {} seconds before next check...",
            SLEEPER
        );

        thread::sleep(Duration::from_secs(SLEEPER));
    }
}