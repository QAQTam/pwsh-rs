use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::thread;

use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn pwsh_rs_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pwsh-rs"))
}

fn run_pwsh(script: &str) -> (i32, String, String) {
    let out = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", script])
        .env("PS_FALLBACK", "0")
        .env("PS_LOG", "0")
        .env("PS_LANG", "en")
        .output()
        .expect("failed to run pwsh-rs");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Spawn a minimal single-threaded local HTTP test server handling `max_requests` connections.
fn spawn_test_http_server(max_requests: usize) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind local test server");
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://127.0.0.1:{}", addr.port());

    let handle = thread::spawn(move || {
        for _ in 0..max_requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));

            // Read request headers + optional Content-Length body
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let mut header_end = None;
            let mut content_length = 0usize;

            loop {
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        raw.extend_from_slice(&buf[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                                header_end = Some(pos + 4);
                                let hdr_str = String::from_utf8_lossy(&raw[..pos]);
                                for line in hdr_str.lines() {
                                    if let Some((k, v)) = line.split_once(':') {
                                        if k.trim().eq_ignore_ascii_case("content-length") {
                                            content_length = v.trim().parse().unwrap_or(0);
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(end) = header_end {
                            if raw.len() >= end + content_length {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }

            let Some(end) = header_end else {
                continue;
            };
            let header_text = String::from_utf8_lossy(&raw[..end]).into_owned();
            let req_body = String::from_utf8_lossy(&raw[end..]).into_owned();
            let first_line = header_text.lines().next().unwrap_or("");
            let mut parts = first_line.split_whitespace();
            let method = parts.next().unwrap_or("GET");
            let path = parts.next().unwrap_or("/");

            let mut auth_hdr = String::new();
            let mut x_test_hdr = String::new();
            for line in header_text.lines().skip(1) {
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("authorization") {
                        auth_hdr = v.trim().to_string();
                    } else if k.trim().eq_ignore_ascii_case("x-test") {
                        x_test_hdr = v.trim().to_string();
                    }
                }
            }

            let (status, ct, extra_hdr, resp_body) = match (method, path) {
                ("GET", "/items") => (
                    "200 OK",
                    "application/json",
                    "X-Custom: hello-winhttp\r\n",
                    r#"[{"id":1,"name":"alpha"},{"id":2,"name":"beta"},{"id":3,"name":"gamma"}]"#
                        .to_string(),
                ),
                ("GET", "/text") => (
                    "200 OK",
                    "text/plain; charset=utf-8",
                    "X-Custom: plain-text\r\n",
                    "hello from local server".to_string(),
                ),
                ("POST", "/echo") => {
                    let json = serde_json::json!({
                        "method": method,
                        "auth": auth_hdr,
                        "x_test": x_test_hdr,
                        "body": req_body,
                    })
                    .to_string();
                    ("200 OK", "application/json", "", json)
                }
                ("GET", "/notfound") => (
                    "404 Not Found",
                    "text/plain",
                    "",
                    "resource missing".to_string(),
                ),
                _ => ("200 OK", "text/plain", "", format!("{} {}", method, path)),
            };

            let resp = format!(
                "HTTP/1.1 {}\r\nContent-Type: {}\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                status,
                ct,
                extra_hdr,
                resp_body.len(),
                resp_body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    (base_url, handle)
}

#[test]
fn invoke_restmethod_and_webrequest_winhttp_flow() {
    let tmp = TempDir::new().unwrap();
    let downloaded = tmp.path().join("downloaded.txt");
    let (base, server) = spawn_test_http_server(6);

    // 1. irm GET JSON array streams objects cleanly into Where-Object
    let (code, stdout, stderr) = run_pwsh(&format!(
        "(irm '{}/items' | Where-Object {{ $_.id -gt 1 }} | ForEach-Object {{ $_.name }}) -join ','",
        base
    ));
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "beta,gamma");

    // 2. iwr GET returns StatusCode, Content, Headers
    let (code, stdout, stderr) = run_pwsh(&format!(
        "$r = iwr '{}/text'; \"$($r.StatusCode)|$($r.Content)|$($r.Headers['X-Custom'])\"",
        base
    ));
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "200|hello from local server|plain-text");

    // 3. irm POST with -Headers, -Authentication Bearer -Token, -ContentType application/json, hashtable -Body
    let (code, stdout, stderr) = run_pwsh(&format!(
        "$r = Invoke-RestMethod -Uri '{}/echo' -Method Post -Headers @{{'X-Test'='pwsh-rs'}} \
         -Authentication Bearer -Token 'tok_xyz' -ContentType 'application/json' -Body @{{msg='hi'}}; \
         \"$($r.method)|$($r.auth)|$($r.x_test)|$($r.body)\"",
        base
    ));
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), r#"POST|Bearer tok_xyz|pwsh-rs|{"msg":"hi"}"#);

    // 4. iwr -OutFile downloads bytes to disk
    let (code, stdout, stderr) = run_pwsh(&format!(
        "Invoke-WebRequest '{}/text' -OutFile '{}'; Get-Content '{}' -Raw",
        base,
        downloaded.display(),
        downloaded.display()
    ));
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "hello from local server");

    // 5. HTTP 404 fails by default
    let (code, _stdout, stderr) = run_pwsh(&format!("Invoke-WebRequest '{}/notfound'", base));
    assert_ne!(code, 0, "expected non-zero exit on HTTP 404");
    assert!(stderr.contains("404"), "stderr: {stderr}");

    // 6. HTTP 404 succeeds with -SkipHttpErrorCheck
    let (code, stdout, stderr) = run_pwsh(&format!(
        "$r = Invoke-WebRequest '{}/notfound' -SkipHttpErrorCheck; \"$($r.StatusCode)|$($r.Content)\"",
        base
    ));
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "404|resource missing");

    server.join().unwrap();

    // 7. Verify PS 7 alias rules: irm/iwr exist, curl/wget are NOT aliased
    let (code, stdout, stderr) = run_pwsh(
        "$a = (Get-Alias irm).Definition; $b = (Get-Alias iwr).Definition; \
         $c = Get-Alias curl -ErrorAction SilentlyContinue; \
         \"$a|$b|$($null -eq $c)\"",
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "Invoke-RestMethod|Invoke-WebRequest|True");
}

#[test]
#[cfg(windows)]
fn clipboard_get_set_append_and_unicode_roundtrip() {
    // Save current clipboard content to avoid clobbering developer clipboard
    let (_c, saved_raw, _e) = run_pwsh("Get-Clipboard -Raw");

    let (code, stdout, stderr) = run_pwsh(
        "'alpha', 'beta' | Set-Clipboard; \
         Set-Clipboard -Value '你好 pwsh-rs' -Append; \
         $lines = Get-Clipboard; \
         \"$($lines.Count)|$($lines -join ',')\"",
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "3|alpha,beta,你好 pwsh-rs");

    // Verify aliases gcb / scb and -PassThru
    let (code, stdout, stderr) =
        run_pwsh("$p = scb -Value 'alias-ok' -PassThru; \"$p|$(gcb -Raw)\"");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "alias-ok|alias-ok");

    // Restore original clipboard if it had text
    let trimmed_saved = saved_raw.trim_end_matches(['\r', '\n']);
    if !trimmed_saved.is_empty() {
        let escaped = trimmed_saved.replace('\'', "''");
        let _ = run_pwsh(&format!("Set-Clipboard -Value '{}'", escaped));
    }
}

#[test]
fn compress_and_expand_archive_roundtrip_update_and_zipslip() {
    let tmp = TempDir::new().unwrap();
    let src_dir = tmp.path().join("src");
    fs::create_dir_all(src_dir.join("sub")).unwrap();
    fs::write(src_dir.join("hello.txt"), "hello world").unwrap();
    fs::write(src_dir.join("sub/nested.txt"), "nested content").unwrap();
    fs::write(tmp.path().join("extra.txt"), "extra file").unwrap();

    // 1. Compress directory (auto-appends .zip) + Expand-Archive + verify contents
    let zip_no_ext = tmp.path().join("bundle");
    let zip_path = tmp.path().join("bundle.zip");
    let out_dir = tmp.path().join("extracted");

    let (code, stdout, stderr) = run_pwsh(&format!(
        "Compress-Archive -Path '{}' -DestinationPath '{}' -CompressionLevel Fastest; \
         Expand-Archive -Path '{}' -DestinationPath '{}'; \
         \"$(Get-Content '{}' -Raw)|$(Get-Content '{}' -Raw)\"",
        src_dir.display(),
        zip_no_ext.display(),
        zip_path.display(),
        out_dir.display(),
        out_dir.join("src/hello.txt").display(),
        out_dir.join("src/sub/nested.txt").display()
    ));
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "hello world|nested content");

    // 2. Compress-Archive -Update adds new file while keeping existing entries
    let out_dir2 = tmp.path().join("extracted2");
    let (code, stdout, stderr) = run_pwsh(&format!(
        "Compress-Archive -Path '{}' -DestinationPath '{}' -Update; \
         Expand-Archive -Path '{}' -DestinationPath '{}'; \
         \"$(Test-Path '{}')|$(Get-Content '{}' -Raw)\"",
        tmp.path().join("extra.txt").display(),
        zip_path.display(),
        zip_path.display(),
        out_dir2.display(),
        out_dir2.join("src/hello.txt").display(),
        out_dir2.join("extra.txt").display()
    ));
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "True|extra file");

    // 3. Expand-Archive refuses overwrite without -Force, succeeds with -Force
    let (code, _stdout, stderr) = run_pwsh(&format!(
        "Expand-Archive -Path '{}' -DestinationPath '{}'",
        zip_path.display(),
        out_dir2.display()
    ));
    assert_ne!(code, 0, "expected error when overwriting without -Force");
    assert!(stderr.contains("already exists"), "stderr: {stderr}");

    let (code, _stdout, stderr) = run_pwsh(&format!(
        "Expand-Archive -Path '{}' -DestinationPath '{}' -Force",
        zip_path.display(),
        out_dir2.display()
    ));
    assert_eq!(code, 0, "stderr: {stderr}");

    // 4. Zip-Slip protection: craft archive containing `../../evil.txt`
    let evil_zip = tmp.path().join("evil.zip");
    {
        let f = File::create(&evil_zip).unwrap();
        let mut zw = ZipWriter::new(f);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        zw.start_file("../../evil.txt", opts).unwrap();
        zw.write_all(b"pwned").unwrap();
        zw.finish().unwrap();
    }
    let safe_dest = tmp.path().join("safe/sub");
    let (code, _stdout, stderr) = run_pwsh(&format!(
        "Expand-Archive -Path '{}' -DestinationPath '{}'",
        evil_zip.display(),
        safe_dest.display()
    ));
    assert_ne!(code, 0, "expected Zip-Slip to be rejected");
    assert!(
        stderr.contains("path traversal"),
        "expected path traversal error, got: {stderr}"
    );
    assert!(
        !tmp.path().join("evil.txt").exists(),
        "Zip-Slip escaped destination!"
    );
}
