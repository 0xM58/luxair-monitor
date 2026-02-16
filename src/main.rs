const ENDPOINT: &str = "https://api.luxair.lu/luxair/flights/departures?date=";
const HEADERS: [(&str, &str); 1] = [("Accept-Language", "fr")];
const SLEEPER: u64 = 30;

use chrono;
use serde_json;
use std::fs;
use std::io::stdin;
use std::process::Command;
use std::thread;
use std::time::Duration;

fn get_current_date() -> String {
    let now: chrono::DateTime<chrono::Utc> = chrono::Utc::now();
    assert_eq!(now.format("%Y-%m-%d").to_string().len(), 10);
    now.format("%Y-%m-%d").to_string()
}

fn from_json_to_expected_arrival_time(json: &str, flight_number: &str) -> String {
    let json: serde_json::Value = serde_json::from_str(json).expect("Failed to parse JSON");
    let estimated_departure: &str = json["departures"]
        .as_array()
        .expect("Failed to get departures array")
        .iter()
        .find(|departure: &&serde_json::Value| {
            departure["flightNumber"]
                .as_str()
                .expect("Failed to get flight number")
                == flight_number
        })
        .expect("Failed to find flight number")["estimatedDeparture"]
        .as_str()
        .expect("Failed to get estimated departure");
    estimated_departure.to_string()
}

fn get_state_file_path(flight_number: &str) -> String {
    format!(".luxair_alert_{}.state", flight_number)
}

fn read_last_departure_time(flight_number: &str) -> Option<String> {
    let path: String = get_state_file_path(flight_number);
    fs::read_to_string(&path).ok()
}

fn write_departure_time(flight_number: &str, departure_time: &str) {
    let path: String = get_state_file_path(flight_number);
    fs::write(&path, departure_time).expect("Failed to write state file");
}

fn send_notification(flight_number: &str, estimated_departure: &str) {
    let message: String = format!(
        "Flight {} departure time: {}",
        flight_number, estimated_departure
    );
    let script: String = format!(
        "display notification \"{}\" with title \"Luxair Alert\"",
        message
    );
    Command::new("osascript")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("Failed to send notification");
}

fn main() {
    println!("Current date: {}", get_current_date());
    println!("Enter your flight number:");
    let mut flight_number: String = String::new();
    stdin()
        .read_line(&mut flight_number)
        .expect("Failed to read line");
    let flight_number: &str = flight_number.trim();
    println!("You entered: {}", flight_number);

    loop {
        let response: reqwest::blocking::Response = reqwest::blocking::Client::new()
            .get(format!("{}{}", ENDPOINT, get_current_date()))
            .headers(
                HEADERS
                    .iter()
                    .map(|(name, value)| {
                        (
                            name.parse().expect("Invalid header name"),
                            value.parse().expect("Invalid header value"),
                        )
                    })
                    .collect(),
            )
            .send()
            .expect("Failed to send request");
        let response_text: String = response.text().expect("Failed to read response text");
        let estimated_departure: String =
            from_json_to_expected_arrival_time(&response_text, flight_number);
        println!("Estimated departure time: {}", estimated_departure);

        // Check if departure time has changed
        if let Some(last_departure_time) = read_last_departure_time(flight_number) {
            if last_departure_time != estimated_departure {
                println!("Departure time has changed!");
                send_notification(flight_number, &estimated_departure);
            }
        } else {
            println!("First check - storing departure time");
            send_notification(flight_number, &estimated_departure);
        }

        write_departure_time(flight_number, &estimated_departure);

        println!("Waiting {} seconds before next check...", SLEEPER);
        thread::sleep(Duration::from_secs(SLEEPER));
    }
}
