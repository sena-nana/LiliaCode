//! A language server for tests. A definition is where the text it last received has `fn helper`. A
//! file given as an argument gets a line with its directory when it starts and when it ends.

use std::io::{self, BufRead, BufReader, Write};

fn write_frame(stdout: &mut impl Write, body: &str) {
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    let _ = stdout.write_all(header.as_bytes());
    let _ = stdout.write_all(body.as_bytes());
    let _ = stdout.flush();
}

fn read_frame(reader: &mut impl BufRead) -> Option<String> {
    let mut len: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            if len.is_some() {
                break;
            }
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().ok();
            }
        }
    }
    let mut buf = vec![0u8; len?];
    reader.read_exact(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

fn extract_id(msg: &str) -> Option<String> {
    let key = "\"id\":";
    let start = msg.find(key)? + key.len();
    let rest = msg[start..].trim_start();
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if end == 0 {
        None
    } else {
        Some(rest[..end].to_owned())
    }
}

fn extract_str(msg: &str, field: &str) -> Option<String> {
    let key = format!("\"{field}\":\"");
    let start = msg.find(&key)? + key.len();
    let rest = &msg[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

fn log(event: &str) {
    let Some(path) = std::env::args_os().nth(1) else {
        return;
    };
    let directory = std::env::current_dir().unwrap();
    let mut file = std::fs::OpenOptions::new();
    let mut file = file.create(true).append(true).open(path).unwrap();
    let line = format!("{event} {}\n", directory.display());
    file.write_all(line.as_bytes()).unwrap();
}

fn main() {
    log("started");
    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut stdout = io::stdout();
    let mut last_uri = String::new();
    let mut helper_line = 0;

    while let Some(msg) = read_frame(&mut reader) {
        if msg.contains("\"method\":\"initialize\"") {
            if let Some(id) = extract_id(&msg) {
                write_frame(
                    &mut stdout,
                    &format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"capabilities\":{{\"textDocumentSync\":1,\"definitionProvider\":true,\"referencesProvider\":true,\"hoverProvider\":true}}}}}}"
                    ),
                );
            }
        } else if msg.contains("\"method\":\"textDocument/didOpen\"")
            || msg.contains("\"method\":\"textDocument/didChange\"")
        {
            if let Some(uri) = extract_str(&msg, "uri") {
                last_uri = uri.clone();
                // The document text is one JSON string, with its line breaks escaped.
                helper_line = msg
                    .split("\\n")
                    .position(|line| line.contains("fn helper"))
                    .unwrap_or(0);
                if uri.ends_with("slow.rs") {
                    write_frame(
                        &mut stdout,
                        "{\"jsonrpc\":\"2.0\",\"id\":9001,\"method\":\"window/workDoneProgress/create\",\"params\":{\"token\":\"idx-1\"}}",
                    );
                    write_frame(
                        &mut stdout,
                        "{\"jsonrpc\":\"2.0\",\"method\":\"$/progress\",\"params\":{\"token\":\"idx-1\",\"value\":{\"kind\":\"begin\",\"title\":\"Indexing\"}}}",
                    );
                    std::thread::sleep(std::time::Duration::from_millis(1450));
                    write_frame(
                        &mut stdout,
                        "{\"jsonrpc\":\"2.0\",\"method\":\"$/progress\",\"params\":{\"token\":\"idx-1\",\"value\":{\"kind\":\"end\"}}}",
                    );
                    write_frame(
                        &mut stdout,
                        &format!(
                            "{{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/publishDiagnostics\",\"params\":{{\"uri\":\"{uri}\",\"diagnostics\":[{{\"range\":{{\"start\":{{\"line\":0,\"character\":0}},\"end\":{{\"line\":0,\"character\":3}}}},\"severity\":2,\"source\":\"fixture-lsp\",\"code\":\"cold\",\"message\":\"cold-start indexing diagnostic\"}}]}}}}"
                        ),
                    );
                } else {
                    write_frame(
                        &mut stdout,
                        &format!(
                            "{{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/publishDiagnostics\",\"params\":{{\"uri\":\"{uri}\",\"diagnostics\":[{{\"range\":{{\"start\":{{\"line\":1,\"character\":16}},\"end\":{{\"line\":1,\"character\":17}}}},\"severity\":2,\"source\":\"fixture-lsp\",\"code\":\"unused\",\"message\":\"unused binding detected by fixture LSP\"}}]}}}}"
                        ),
                    );
                }
            }
        } else if msg.contains("\"method\":\"textDocument/didClose\"") {
            // Acknowledge cleanly without crashing.
        } else if msg.contains("\"method\":\"textDocument/definition\"") {
            if let Some(id) = extract_id(&msg) {
                let uri = extract_str(&msg, "uri").unwrap_or_else(|| last_uri.clone());
                write_frame(
                    &mut stdout,
                    &format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":[{{\"uri\":\"{uri}\",\"range\":{{\"start\":{{\"line\":{helper_line},\"character\":3}},\"end\":{{\"line\":{helper_line},\"character\":9}}}}}}]}}"
                    ),
                );
            }
        } else if msg.contains("\"method\":\"textDocument/references\"") {
            if let Some(id) = extract_id(&msg) {
                let uri = extract_str(&msg, "uri").unwrap_or_else(|| last_uri.clone());
                write_frame(
                    &mut stdout,
                    &format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":[{{\"uri\":\"{uri}\",\"range\":{{\"start\":{{\"line\":0,\"character\":3}},\"end\":{{\"line\":0,\"character\":9}}}}}},{{\"uri\":\"{uri}\",\"range\":{{\"start\":{{\"line\":1,\"character\":20}},\"end\":{{\"line\":1,\"character\":26}}}}}}]}}"
                    ),
                );
            }
        } else if msg.contains("\"method\":\"textDocument/hover\"") {
            if let Some(id) = extract_id(&msg) {
                write_frame(
                    &mut stdout,
                    &format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"contents\":{{\"kind\":\"markdown\",\"value\":\"```rust\\nfn helper() -> i32\\n```\"}}}}}}"
                    ),
                );
            }
        } else if msg.contains("\"method\":\"textDocument/completion\"") {
            if let Some(id) = extract_id(&msg) {
                write_frame(
                    &mut stdout,
                    &format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":[{{\"label\":\"helper_fn\",\"kind\":3,\"detail\":\"fn() -> i32\"}}]}}"
                    ),
                );
            }
        } else if msg.contains("\"method\":\"shutdown\"") {
            if let Some(id) = extract_id(&msg) {
                write_frame(
                    &mut stdout,
                    &format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":null}}"),
                );
            }
        } else if msg.contains("\"method\":\"exit\"") {
            break;
        }
    }
    log("ended");
}
