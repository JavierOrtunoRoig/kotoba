use serde::Serialize;
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Serialize)]
pub struct ConnectionStatus {
    pub profile: Option<String>,
}

fn check_at(url: &str) -> Result<ConnectionStatus, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(4))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let call = |action: &str| -> Result<Value, String> {
        let response = client.post(url).json(&json!({"action": action, "version": 6}))
            .send().map_err(|_| "Cannot reach AnkiConnect. Start Anki and check that AnkiConnect is installed and running.".to_string())?
            .error_for_status().map_err(|e| format!("AnkiConnect returned an HTTP error: {e}"))?;
        let value: Value = response
            .json()
            .map_err(|_| "AnkiConnect returned an invalid response.".to_string())?;
        if !value.get("error").is_some_and(Value::is_null) {
            return Err(format!(
                "AnkiConnect error: {}",
                value.get("error").unwrap_or(&Value::Null)
            ));
        }
        value
            .get("result")
            .cloned()
            .ok_or_else(|| "AnkiConnect returned an invalid response.".to_string())
    };
    let version = call("version")?;
    if version.as_u64().unwrap_or(0) < 6 {
        return Err(
            "AnkiConnect API version 6 is required. Update the add-on and restart Anki."
                .to_string(),
        );
    }
    // A profile name is informative, not a persistent collection identity.
    let profile = call("getActiveProfile")
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .filter(|v| !v.trim().is_empty());
    Ok(ConnectionStatus { profile })
}

pub fn check() -> Result<ConnectionStatus, String> {
    check_at(&crate::ankideck::endpoint())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn server(responses: Vec<&'static str>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut data = Vec::new();
                let mut buf = [0; 4096];
                loop {
                    let n = stream.read(&mut buf).unwrap();
                    data.extend_from_slice(&buf[..n]);
                    if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&data[..end]);
                        let length = headers
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|n| n.trim().parse::<usize>().ok())
                            })
                            .unwrap();
                        if data.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                requests.push(String::from_utf8(data).unwrap());
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response.len(),
                    response
                )
                .unwrap();
            }
            requests
        });
        (url, handle)
    }

    #[test]
    fn connection_reports_active_profile_without_mutating_anki() {
        let (url, server) = server(vec![
            r#"{"result":6,"error":null}"#,
            r#"{"result":"Japanese","error":null}"#,
        ]);
        let status = check_at(&url).unwrap();
        assert_eq!(status.profile.as_deref(), Some("Japanese"));
        let requests = server.join().unwrap();
        assert!(requests[0].contains(r#""action":"version""#));
        assert!(requests[1].contains(r#""action":"getActiveProfile""#));
    }

    #[test]
    fn unsupported_profile_identification_stays_unverified() {
        let (url, server) = server(vec![
            r#"{"result":6,"error":null}"#,
            r#"{"result":null,"error":"unsupported action"}"#,
        ]);
        assert!(check_at(&url).unwrap().profile.is_none());
        server.join().unwrap();
    }

    #[test]
    fn unavailable_server_returns_actionable_failure() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        assert!(check_at(&url).err().unwrap().contains("Start Anki"));
    }
    #[test]
    fn default_settings_leave_ankiconnect_disabled() {
        assert!(!crate::models::Settings::default().ankiconnect_enabled);
    }
}
