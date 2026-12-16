use quickextract_core::{extract, Request};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, Write};
#[derive(Deserialize)]
struct Envelope {
    id: String,
    #[serde(flatten)]
    request: Request,
}
#[derive(Serialize)]
struct Response {
    id: String,
    ok: bool,
    #[serde(flatten)]
    report: Option<quickextract_core::Report>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}
fn main() {
    let stdin = io::stdin();
    let mut out = io::BufWriter::new(io::stdout());
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(x) => x,
            Err(e) => {
                let _ = writeln!(
                    out,
                    "{{\"id\":\"\",\"ok\":false,\"error\":{:?}}}",
                    e.to_string()
                );
                break;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Envelope>(&line) {
            Ok(e) => match extract(&e.request) {
                Ok(r) => Response {
                    id: e.id,
                    ok: true,
                    report: Some(r),
                    error: None,
                },
                Err(err) => Response {
                    id: e.id,
                    ok: false,
                    report: None,
                    error: Some(format!("{err:#}")),
                },
            },
            Err(err) => Response {
                id: String::new(),
                ok: false,
                report: None,
                error: Some(format!("invalid request: {err}")),
            },
        };
        serde_json::to_writer(&mut out, &response).ok();
        writeln!(out).ok();
        out.flush().ok();
    }
}
