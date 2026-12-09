//! @NAME@'s service. The shell starts it and talks JSON lines on stdin and stdout:
//! requests `{"id":1,"method":"hello","params":{}}`, replies `{"id":1,"result":...}` or
//! `{"id":1,"error":"..."}`, and events `{"event":"tick","data":{...}}` at any time.
//! Diagnostics go to stderr. Add serde_json when the protocol grows past this.

use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let at = line.find(&format!("\"{key}\""))? + key.len() + 2;
    let rest = line[at..].trim_start().strip_prefix(':')?.trim_start();
    let end = rest.find([',', '}']).unwrap_or(rest.len());
    Some(rest[..end].trim().trim_matches('"'))
}

fn main() {
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let ticker = out.clone();
    std::thread::spawn(move || {
        for n in 1u64.. {
            std::thread::sleep(Duration::from_secs(5));
            let mut o = ticker.lock().unwrap();
            let _ = writeln!(o, "{{\"event\":\"tick\",\"data\":{{\"count\":{n}}}}}");
            let _ = o.flush();
        }
    });
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let id = field(&line, "id").unwrap_or("null").to_string();
        let reply = match field(&line, "method") {
            Some("hello") => format!("{{\"id\":{id},\"result\":{{\"greeting\":\"Hello from @NAME@'s service\"}}}}"),
            other => format!("{{\"id\":{id},\"error\":\"unknown method {}\"}}", other.unwrap_or("")),
        };
        let mut o = out.lock().unwrap();
        let _ = writeln!(o, "{reply}");
        let _ = o.flush();
    }
}
