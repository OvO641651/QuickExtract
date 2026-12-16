use quickextract_core::{extract, probe_output, Request};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
#[derive(Deserialize)]
#[serde(untagged)]
enum Envelope {
    Probe {
        op: ProbeOp,
        id: String,
        output: PathBuf,
    },
    Extract {
        id: String,
        #[serde(flatten)]
        request: Request,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ProbeOp {
    ProbeOutput,
}
#[derive(Serialize)]
struct Response {
    id: String,
    ok: bool,
    #[serde(flatten)]
    report: Option<quickextract_core::Report>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    available_bytes: Option<u64>,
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
            Ok(Envelope::Probe {
                op: ProbeOp::ProbeOutput,
                id,
                output,
            }) => match probe_output(&output) {
                Ok(bytes) => Response {
                    id,
                    ok: true,
                    report: None,
                    error: None,
                    available_bytes: Some(bytes),
                },
                Err(err) => Response {
                    id,
                    ok: false,
                    report: None,
                    error: Some(format!("{err:#}")),
                    available_bytes: None,
                },
            },
            Ok(Envelope::Extract { id, request }) => match extract(&request) {
                Ok(report) => Response {
                    id,
                    ok: true,
                    report: Some(report),
                    error: None,
                    available_bytes: None,
                },
                Err(err) => Response {
                    id,
                    ok: false,
                    report: None,
                    error: Some(format!("{err:#}")),
                    available_bytes: None,
                },
            },
            Err(err) => Response {
                id: String::new(),
                ok: false,
                report: None,
                error: Some(format!("请求无效: {err}")),
                available_bytes: None,
            },
        };
        serde_json::to_writer(&mut out, &response).ok();
        writeln!(out).ok();
        out.flush().ok();
    }
}
