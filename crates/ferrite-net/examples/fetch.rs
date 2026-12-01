//! Fetches a URL and prints what the network stack saw.
//!
//! `cargo run -p ferrite-net --example fetch -- <url> [--body]`

use std::process::ExitCode;
use std::time::Duration;

use ferrite_net::{Destination, NetConfig, NetService, Request, Span, Timing};

fn ms(duration: Duration) -> String {
    format!("{:.1} ms", duration.as_secs_f64() * 1000.0)
}

fn span(name: &str, span: Option<Span>) {
    if let Some(span) = span {
        println!(
            "  {name:<12} {:>10} .. {:>10}  ({})",
            ms(span.start),
            ms(span.end),
            ms(span.duration())
        );
    }
}

fn print_timing(timing: &Timing) {
    println!("Timing:");
    span("redirects", timing.redirect);
    println!("  {:<12} {:>10}", "fetch start", ms(timing.fetch_start));
    span("dns", timing.dns);
    span("connect", timing.connect);
    span("tls", timing.tls);
    if let Some(sent) = timing.request_sent {
        println!("  {:<12} {:>10}", "request sent", ms(sent));
    }
    if let Some(first) = timing.first_byte {
        println!("  {:<12} {:>10}", "first byte", ms(first));
    }
    if let Some(end) = timing.end {
        println!("  {:<12} {:>10}", "end", ms(end));
    }
    println!(
        "  connection   {} ({})",
        timing
            .connection_id
            .map_or_else(|| "-".to_string(), |id| format!("#{id}")),
        if timing.reused_connection {
            "reused"
        } else {
            "new"
        }
    );
}

fn main() -> ExitCode {
    let mut url = None;
    let mut show_body = false;
    for arg in std::env::args().skip(1) {
        if arg == "--body" {
            show_body = true;
        } else {
            url = Some(arg);
        }
    }
    let Some(url) = url else {
        eprintln!("usage: fetch <url> [--body]");
        return ExitCode::from(2);
    };
    let request = match Request::parse(&url) {
        Ok(request) => request.with_destination(Destination::Document),
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(2);
        }
    };
    let net = match NetService::new(NetConfig::default()) {
        Ok(net) => net,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let response = match net.fetch_blocking(request) {
        Ok(response) => response,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let head = &response.head;
    let status_line = format!(
        "{} {} {}",
        head.version,
        head.status.as_u16(),
        head.status_text
    );
    println!("{}", status_line.trim_end());
    println!("URL: {}", head.url);
    if head.redirected {
        println!("Redirect chain:");
        for (i, hop) in head.url_list.iter().enumerate() {
            println!("  {i}: {hop}");
        }
    }
    if let Some(addr) = head.remote_addr {
        println!("Remote address: {addr}");
    }
    println!(
        "Cache: {}",
        match (head.from_cache, head.revalidated) {
            (true, true) => "revalidated",
            (true, false) => "hit",
            _ => "network",
        }
    );
    match &head.security {
        Some(security) => {
            println!("TLS:");
            println!("  protocol     {}", security.protocol);
            println!("  cipher       {}", security.cipher_suite);
            if let Some(group) = &security.key_exchange_group {
                println!("  key exchange {group}");
            }
            println!("  ALPN         {}", security.alpn.as_deref().unwrap_or("-"));
            println!("  resumed      {}", security.resumed);
            println!("  chain length {}", security.certificate_chain_length);
            if let Some(certificate) = &security.certificate {
                println!("  subject      {}", certificate.subject);
                println!("  issuer       {}", certificate.issuer);
                if let (Some(from), Some(to)) = (&certificate.not_before, &certificate.not_after) {
                    println!("  valid        {from} .. {to}");
                }
                if !certificate.subject_alt_names.is_empty() {
                    let names = &certificate.subject_alt_names;
                    let shown: Vec<&str> = names.iter().take(8).map(String::as_str).collect();
                    let more = names.len().saturating_sub(shown.len());
                    println!(
                        "  SANs         {}{}",
                        shown.join(", "),
                        if more > 0 {
                            format!(" (+{more} more)")
                        } else {
                            String::new()
                        }
                    );
                }
            }
        }
        None => println!("TLS: none"),
    }
    println!("Headers:");
    for (name, value) in &head.headers {
        println!("  {name}: {}", String::from_utf8_lossy(value.as_bytes()));
    }
    print_timing(&head.timing);
    println!("Body: {} bytes (decoded)", response.body.len());
    if show_body {
        println!();
        println!("{}", response.text_lossy());
    }
    ExitCode::SUCCESS
}
