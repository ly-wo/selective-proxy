use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const SERVICE_NAME: &str = "selective-proxy.service";
const DEFAULT_CONFIG_PATH: &str = "/etc/selective-proxy/config.toml";
const DEFAULT_BIN_PATH: &str = "/usr/local/bin/selective-proxy";
const DEFAULT_SERVICE_PATH: &str = "/etc/systemd/system/selective-proxy.service";
const DEFAULT_ENV_FILE: &str = "/root/.config/codex-cursor-proxy.env";
const DEFAULT_LISTEN: &str = "127.0.0.1:7899";
const DEFAULT_UPSTREAM: &str = "http://127.0.0.1:7890";
const DEFAULT_USER: &str = "proxy";
const DEFAULT_GROUP: &str = "proxy";
const MAX_HEADER_BYTES: usize = 1024 * 1024;

static RELOAD_REQUESTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn on_sighup(_signal: i32) {
    RELOAD_REQUESTED.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
extern "C" {
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}

#[cfg(unix)]
fn install_signal_handlers() {
    const SIGHUP: i32 = 1;
    unsafe {
        let _ = signal(SIGHUP, on_sighup);
    }
}

#[cfg(not(unix))]
fn install_signal_handlers() {}

#[derive(Clone, Debug)]
struct RuntimeConfig {
    connect_timeout: Duration,
    routes: Vec<ProxyRoute>,
}

#[derive(Clone, Debug)]
struct ProxyRoute {
    upstream_host: String,
    upstream_port: u16,
    proxy_domains: Vec<String>,
}

#[derive(Clone, Debug, Default)]
struct RouteDraft {
    upstream_proxy: Option<String>,
    proxy_domains: Vec<String>,
}

#[derive(Clone, Debug)]
struct RunOptions {
    config_path: PathBuf,
    listen: String,
    reload_interval: Duration,
}

struct ConfigManager {
    path: PathBuf,
    current: RwLock<RuntimeConfig>,
    mtime: Mutex<Option<SystemTime>>,
    last_check: Mutex<Instant>,
    reload_interval: Duration,
}

#[derive(Debug)]
struct ParsedRequest {
    method: String,
    host: String,
    port: u16,
    direct_bytes: Vec<u8>,
}

fn main() {
    if let Err(err) = dispatch() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

fn dispatch() -> Result<(), String> {
    let mut args: Vec<String> = env::args().skip(1).collect();
    let command = args.first().map(String::as_str).unwrap_or("help");

    match command {
        "run" => {
            args.remove(0);
            run(parse_run_options(&args)?)?;
        }
        "install" => {
            args.remove(0);
            install(parse_install_options(&args)?)?;
        }
        "uninstall" => {
            args.remove(0);
            uninstall(parse_uninstall_options(&args)?)?;
        }
        "status" => status()?,
        "logs" => {
            args.remove(0);
            logs(parse_logs_options(&args)?)?;
        }
        "reload" => reload_service()?,
        "test" => {
            args.remove(0);
            test_proxy(parse_test_options(&args)?)?;
        }
        "doctor" => doctor()?,
        "route" => {
            args.remove(0);
            route_command(&args)?;
        }
        "config" => {
            args.remove(0);
            config_command(&args)?;
        }
        "completion" => {
            args.remove(0);
            completion_command(&args)?;
        }
        "prompt" | "prompts" => print_prompt(),
        "usage" | "help" | "-h" | "--help" => print_help(),
        "version" | "-V" | "--version" => println!("selective-proxy {VERSION}"),
        other => {
            return Err(format!(
                "unknown command '{other}'. Run 'selective-proxy help'."
            ));
        }
    }

    Ok(())
}

fn print_help() {
    println!(
        r#"selective-proxy {VERSION}

USAGE:
  selective-proxy <COMMAND> [OPTIONS]

COMMANDS:
  run                  Run the local selective proxy
  install              Install binary, config, systemd service, and optional env file
  uninstall            Stop and remove the systemd service
  status               Show systemd service status
  logs                 Show service logs
  reload               Send SIGHUP to reload config immediately
  test                 Test requests through the local proxy with curl
  doctor               Run local health checks
  route <host>         Print whether a host is proxied or direct by current config
  config print         Print the active config file
  config default       Print a default config
  completion <shell>   Print shell completion script: bash, zsh, fish
  prompt               Print a maintenance prompt for Codex/Cursor agents
  usage|help           Show this help
  version              Show version

COMMON EXAMPLES:
  docker build --output type=local,dest=dist .
  sudo ./dist/selective-proxy install --force --write-env
  selective-proxy run --config /etc/selective-proxy/config.toml --listen 127.0.0.1:7899
  selective-proxy test
  selective-proxy completion bash > /etc/bash_completion.d/selective-proxy
"#
    );
}

fn parse_run_options(args: &[String]) -> Result<RunOptions, String> {
    let mut config_path = PathBuf::from(DEFAULT_CONFIG_PATH);
    let mut listen = DEFAULT_LISTEN.to_string();
    let mut reload_interval = Duration::from_secs(1);
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "--config" | "-c" => {
                i += 1;
                config_path = PathBuf::from(value_at(args, i, "--config")?);
            }
            "--listen" | "-l" => {
                i += 1;
                listen = value_at(args, i, "--listen")?;
            }
            "--reload-interval" => {
                i += 1;
                let value = value_at(args, i, "--reload-interval")?;
                reload_interval = Duration::from_secs_f64(parse_positive_f64(&value, "--reload-interval")?);
            }
            "--help" | "-h" => {
                print_run_help();
                std::process::exit(0);
            }
            other => return Err(format!("unknown run option '{other}'")),
        }
        i += 1;
    }

    Ok(RunOptions {
        config_path,
        listen,
        reload_interval,
    })
}

fn print_run_help() {
    println!(
        r#"USAGE:
  selective-proxy run [OPTIONS]

OPTIONS:
  -c, --config <PATH>           Config file path [default: /etc/selective-proxy/config.toml]
  -l, --listen <HOST:PORT>      Listen address [default: 127.0.0.1:7899]
      --reload-interval <SECS>  Config mtime polling interval [default: 1]
"#
    );
}

fn run(options: RunOptions) -> Result<(), String> {
    install_signal_handlers();
    let listen_addr = parse_socket_addr(&options.listen)?;
    let initial = read_config(&options.config_path)?;
    let manager = Arc::new(ConfigManager::new(
        options.config_path.clone(),
        initial,
        options.reload_interval,
    )?);

    let listener = TcpListener::bind(listen_addr)
        .map_err(|err| format!("failed to listen on {listen_addr}: {err}"))?;

    log_info(&format!("listening on {listen_addr}"));
    manager.log_current("loaded config");

    for accepted in listener.incoming() {
        if RELOAD_REQUESTED.swap(false, Ordering::SeqCst) {
            manager.reload(true);
        } else {
            manager.maybe_reload();
        }

        match accepted {
            Ok(stream) => {
                let peer = stream.peer_addr().ok();
                let manager = Arc::clone(&manager);
                thread::spawn(move || {
                    if let Err(err) = handle_client(stream, manager) {
                        match peer {
                            Some(addr) => log_warn(&format!("{addr} failed: {err}")),
                            None => log_warn(&format!("client failed: {err}")),
                        }
                    }
                });
            }
            Err(err) => log_warn(&format!("accept failed: {err}")),
        }
    }

    Ok(())
}

impl ConfigManager {
    fn new(path: PathBuf, initial: RuntimeConfig, reload_interval: Duration) -> Result<Self, String> {
        let mtime = fs::metadata(&path).and_then(|metadata| metadata.modified()).ok();
        Ok(Self {
            path,
            current: RwLock::new(initial),
            mtime: Mutex::new(mtime),
            last_check: Mutex::new(Instant::now()),
            reload_interval,
        })
    }

    fn snapshot(&self) -> RuntimeConfig {
        self.current
            .read()
            .expect("config lock poisoned")
            .clone()
    }

    fn maybe_reload(&self) {
        let mut last_check = self.last_check.lock().expect("reload lock poisoned");
        if last_check.elapsed() < self.reload_interval {
            return;
        }
        *last_check = Instant::now();
        drop(last_check);
        self.reload(false);
    }

    fn reload(&self, force: bool) {
        let next_mtime = match fs::metadata(&self.path).and_then(|metadata| metadata.modified()) {
            Ok(mtime) => Some(mtime),
            Err(err) => {
                log_warn(&format!(
                    "cannot stat config file {}: {}; keeping previous config",
                    self.path.display(),
                    err
                ));
                return;
            }
        };

        if !force {
            let mtime = self.mtime.lock().expect("mtime lock poisoned");
            if *mtime == next_mtime {
                return;
            }
        }

        match read_config(&self.path) {
            Ok(next) => {
                *self.current.write().expect("config lock poisoned") = next;
                *self.mtime.lock().expect("mtime lock poisoned") = next_mtime;
                self.log_current("loaded config");
            }
            Err(err) => log_warn(&format!(
                "config reload failed for {}: {}; keeping previous config",
                self.path.display(),
                err
            )),
        }
    }

    fn log_current(&self, prefix: &str) {
        let config = self.snapshot();
        log_info(&format!("{prefix} from {}", self.path.display()));
        log_info(&format!("proxy routes: {}", config.routes.len()));
        for (index, route) in config.routes.iter().enumerate() {
            log_info(&format!(
                "route #{} via {}:{} for {}",
                index + 1,
                route.upstream_host,
                route.upstream_port,
                route.proxy_domains.join(", ")
            ));
        }
    }
}

fn handle_client(mut client: TcpStream, manager: Arc<ConfigManager>) -> Result<(), String> {
    client
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|err| format!("failed to set client read timeout: {err}"))?;
    let request = read_headers(&mut client)?;
    client
        .set_read_timeout(None)
        .map_err(|err| format!("failed to clear client read timeout: {err}"))?;

    if request.is_empty() {
        return Ok(());
    }

    let parsed = parse_request(&request)?;
    let config = manager.snapshot();

    if let Some(route) = find_proxy_route(&parsed.host, &config.routes) {
        log_info(&format!(
            "proxy  {}:{} via {}:{}",
            parsed.host, parsed.port, route.upstream_host, route.upstream_port
        ));
        let mut upstream = connect(&route.upstream_host, route.upstream_port, config.connect_timeout)?;
        upstream
            .write_all(&request)
            .map_err(|err| format!("failed to send request to upstream proxy: {err}"))?;
        relay(client, upstream)?;
        return Ok(());
    }

    log_info(&format!("direct {}:{}", parsed.host, parsed.port));
    let mut remote = connect(&parsed.host, parsed.port, config.connect_timeout)?;
    if parsed.method.eq_ignore_ascii_case("CONNECT") {
        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .map_err(|err| format!("failed to send CONNECT response: {err}"))?;
    } else {
        remote
            .write_all(&parsed.direct_bytes)
            .map_err(|err| format!("failed to send direct HTTP request: {err}"))?;
    }
    relay(client, remote)?;
    Ok(())
}

fn read_headers(stream: &mut TcpStream) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    let mut buf = [0_u8; 16 * 1024];
    loop {
        let read = stream
            .read(&mut buf)
            .map_err(|err| format!("failed reading request headers: {err}"))?;
        if read == 0 {
            break;
        }
        data.extend_from_slice(&buf[..read]);
        if data.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if data.len() > MAX_HEADER_BYTES {
            return Err("request headers exceeded 1 MiB".to_string());
        }
    }
    Ok(data)
}

fn parse_request(data: &[u8]) -> Result<ParsedRequest, String> {
    let text = String::from_utf8_lossy(data);
    let header_end = text.find("\r\n\r\n").unwrap_or(text.len());
    let header_text = &text[..header_end];
    let mut lines = header_text.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| "missing HTTP request line".to_string())?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| "missing HTTP method".to_string())?
        .to_string();
    let target = parts
        .next()
        .ok_or_else(|| "missing HTTP target".to_string())?
        .to_string();
    let version = parts
        .next()
        .ok_or_else(|| "missing HTTP version".to_string())?
        .to_string();

    if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = split_host_port(&target, 443)?;
        return Ok(ParsedRequest {
            method,
            host,
            port,
            direct_bytes: data.to_vec(),
        });
    }

    if target.starts_with("http://") || target.starts_with("https://") {
        let parsed = parse_absolute_url(&target)?;
        let direct_target = if parsed.path_and_query.is_empty() {
            "/".to_string()
        } else {
            parsed.path_and_query
        };
        let direct_bytes = rewrite_request_line(data, &method, &direct_target, &version)?;
        return Ok(ParsedRequest {
            method,
            host: parsed.host,
            port: parsed.port,
            direct_bytes,
        });
    }

    let host_header = header_text
        .split("\r\n")
        .skip(1)
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("host") {
                Some(value.trim().to_string())
            } else {
                None
            }
        })
        .ok_or_else(|| "origin-form request has no Host header".to_string())?;
    let (host, port) = split_host_port(&host_header, 80)?;
    let direct_bytes = rewrite_request_line(data, &method, &target, &version)?;
    Ok(ParsedRequest {
        method,
        host,
        port,
        direct_bytes,
    })
}

struct ParsedUrl {
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_absolute_url(value: &str) -> Result<ParsedUrl, String> {
    let (scheme, rest) = value
        .split_once("://")
        .ok_or_else(|| format!("invalid absolute URL '{value}'"))?;
    let default_port = if scheme.eq_ignore_ascii_case("https") { 443 } else { 80 };
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    let (host, port) = split_host_port(authority, default_port)?;
    Ok(ParsedUrl {
        host,
        port,
        path_and_query: path.to_string(),
    })
}

fn rewrite_request_line(data: &[u8], method: &str, target: &str, version: &str) -> Result<Vec<u8>, String> {
    let text = String::from_utf8_lossy(data);
    let (header, body) = match text.find("\r\n\r\n") {
        Some(index) => (&text[..index], &data[index + 4..]),
        None => (text.as_ref(), &[][..]),
    };

    let mut lines = header.split("\r\n");
    let _old = lines.next();
    let mut out = format!("{method} {target} {version}\r\n");
    for line in lines {
        if line
            .split_once(':')
            .map(|(name, _)| name.eq_ignore_ascii_case("proxy-connection"))
            .unwrap_or(false)
        {
            continue;
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(body);
    Ok(bytes)
}

fn relay(left: TcpStream, right: TcpStream) -> Result<(), String> {
    let mut left_read = left
        .try_clone()
        .map_err(|err| format!("failed to clone left stream: {err}"))?;
    let mut left_write = left;
    let mut right_read = right
        .try_clone()
        .map_err(|err| format!("failed to clone right stream: {err}"))?;
    let mut right_write = right;

    let a_to_b = thread::spawn(move || {
        let _ = io::copy(&mut left_read, &mut right_write);
        let _ = right_write.shutdown(Shutdown::Write);
    });
    let b_to_a = thread::spawn(move || {
        let _ = io::copy(&mut right_read, &mut left_write);
        let _ = left_write.shutdown(Shutdown::Write);
    });

    let _ = a_to_b.join();
    let _ = b_to_a.join();
    Ok(())
}

fn connect(host: &str, port: u16, timeout: Duration) -> Result<TcpStream, String> {
    let mut last_error = None;
    let addrs = (host, port)
        .to_socket_addrs()
        .map_err(|err| format!("failed resolving {host}:{port}: {err}"))?;

    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Err(err) => last_error = Some(err),
        }
    }

    Err(format!(
        "failed connecting to {host}:{port}: {}",
        last_error
            .map(|err| err.to_string())
            .unwrap_or_else(|| "no addresses resolved".to_string())
    ))
}

fn read_config(path: &Path) -> Result<RuntimeConfig, String> {
    let text = fs::read_to_string(path)
        .map_err(|err| format!("failed reading config {}: {err}", path.display()))?;
    parse_config(&text)
}

fn parse_config(text: &str) -> Result<RuntimeConfig, String> {
    let mut upstream_proxy = Some(DEFAULT_UPSTREAM.to_string());
    let mut connect_timeout_secs = 10_f64;
    let mut proxy_domains = Vec::new();
    let mut route_drafts: Vec<RouteDraft> = Vec::new();
    let mut current_route: Option<usize> = None;
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let line = strip_comment(lines[i]).trim().to_string();
        i += 1;
        if line.is_empty() {
            continue;
        }

        if let Some(table) = parse_array_table(&line) {
            match table.as_str() {
                "proxy_routes" | "routes" => {
                    route_drafts.push(RouteDraft::default());
                    current_route = Some(route_drafts.len() - 1);
                }
                _ => current_route = None,
            }
            continue;
        }

        let (key, value) = match line.split_once('=') {
            Some((key, value)) => (key.trim(), value.trim().to_string()),
            None => continue,
        };

        match key {
            "upstream_proxy" => {
                let parsed = parse_toml_string(&value)?;
                if let Some(index) = current_route {
                    route_drafts[index].upstream_proxy = Some(parsed);
                } else {
                    upstream_proxy = Some(parsed);
                }
            }
            "connect_timeout_secs" | "timeout" => {
                connect_timeout_secs = parse_positive_f64(value.trim_matches('"'), key)?;
            }
            "proxy_domains" | "domains" => {
                let mut array_text = value;
                while !array_text.contains(']') && i < lines.len() {
                    array_text.push('\n');
                    array_text.push_str(lines[i]);
                    i += 1;
                }
                let parsed = parse_toml_string_array(&array_text)?;
                if let Some(index) = current_route {
                    route_drafts[index].proxy_domains = parsed;
                } else {
                    proxy_domains = parsed;
                }
            }
            _ => {}
        }
    }

    let mut routes = Vec::new();
    if !proxy_domains.is_empty() {
        routes.push(build_proxy_route(
            upstream_proxy.as_deref().unwrap_or(DEFAULT_UPSTREAM),
            proxy_domains,
            "top-level proxy_domains",
        )?);
    }

    for (index, draft) in route_drafts.into_iter().enumerate() {
        let label = format!("proxy_routes #{}", index + 1);
        let upstream = draft
            .upstream_proxy
            .or_else(|| upstream_proxy.clone())
            .unwrap_or_else(|| DEFAULT_UPSTREAM.to_string());
        routes.push(build_proxy_route(&upstream, draft.proxy_domains, &label)?);
    }

    if routes.is_empty() {
        return Err("config must define non-empty proxy_domains or [[proxy_routes]]".to_string());
    }

    Ok(RuntimeConfig {
        connect_timeout: Duration::from_secs_f64(connect_timeout_secs),
        routes,
    })
}

fn build_proxy_route(
    upstream_proxy: &str,
    proxy_domains: Vec<String>,
    label: &str,
) -> Result<ProxyRoute, String> {
    let (upstream_host, upstream_port) = parse_upstream_proxy(upstream_proxy)?;
    let proxy_domains: Vec<String> = proxy_domains
        .into_iter()
        .map(|item| normalize_host(&item))
        .filter(|item| !item.is_empty())
        .collect();
    if proxy_domains.is_empty() {
        return Err(format!("{label} must define non-empty proxy_domains"));
    }
    Ok(ProxyRoute {
        upstream_host,
        upstream_port,
        proxy_domains,
    })
}

fn parse_array_table(line: &str) -> Option<String> {
    let inner = line.strip_prefix("[[")?.strip_suffix("]]")?.trim();
    if inner.is_empty() {
        return None;
    }
    Some(inner.to_string())
}

fn default_config(upstream: &str) -> String {
    format!(
        r#"# Routing changes in this file are hot-reloaded for new connections.
# Changing the listen address still requires restarting the service/process.

connect_timeout_secs = 10

[[proxy_routes]]
upstream_proxy = "{upstream}"
proxy_domains = [
  "openai.com",
  "chatgpt.com",
  "oaistatic.com",
  "oaiusercontent.com",
  "openaiusercontent.com",
  "cursor.sh",
  "cursor.com",
  "cursorapi.com",
  "cursor-cdn.com",
  "anysphere-binaries.s3.us-east-1.amazonaws.com",
  "cloud-agent-artifacts.s3.us-east-1.amazonaws.com",
]

# Add more route blocks to send different domains through different proxies.
# The most specific matching domain wins, so api.openai.com can override openai.com.
#
# [[proxy_routes]]
# upstream_proxy = "http://127.0.0.1:7891"
# proxy_domains = [
#   "api.openai.com",
#   "anthropic.com",
# ]
"#
    )
}

fn strip_comment(line: &str) -> String {
    let mut in_string = false;
    let mut escaped = false;
    let mut out = String::new();

    for ch in line.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && in_string {
            out.push(ch);
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_string = !in_string;
            out.push(ch);
            continue;
        }
        if ch == '#' && !in_string {
            break;
        }
        out.push(ch);
    }

    out
}

fn parse_toml_string(value: &str) -> Result<String, String> {
    let strings = parse_toml_string_array(&format!("[{value}]"))?;
    strings
        .into_iter()
        .next()
        .ok_or_else(|| format!("expected TOML string, got '{value}'"))
}

fn parse_toml_string_array(value: &str) -> Result<Vec<String>, String> {
    let mut strings = Vec::new();
    let mut current = String::new();
    let mut in_string = false;
    let mut escaped = false;

    for ch in value.chars() {
        if escaped {
            current.push(match ch {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                '"' => '"',
                '\\' => '\\',
                other => other,
            });
            escaped = false;
            continue;
        }

        if in_string && ch == '\\' {
            escaped = true;
            continue;
        }

        if ch == '"' {
            if in_string {
                strings.push(current.clone());
                current.clear();
                in_string = false;
            } else {
                in_string = true;
            }
            continue;
        }

        if in_string {
            current.push(ch);
        }
    }

    if in_string {
        return Err("unterminated TOML string".to_string());
    }
    Ok(strings)
}

fn parse_upstream_proxy(value: &str) -> Result<(String, u16), String> {
    let value = value.trim();
    if let Some(rest) = value.strip_prefix("http://") {
        let authority = rest.split('/').next().unwrap_or(rest);
        return split_host_port(authority, 80);
    }
    if value.contains("://") {
        return Err("only http upstream proxies are supported".to_string());
    }
    split_host_port(value, 80)
}

fn split_host_port(value: &str, default_port: u16) -> Result<(String, u16), String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("empty host".to_string());
    }

    if let Some(rest) = value.strip_prefix('[') {
        let (host, suffix) = rest
            .split_once(']')
            .ok_or_else(|| format!("invalid bracketed host '{value}'"))?;
        let port = if let Some(port) = suffix.strip_prefix(':') {
            port.parse::<u16>()
                .map_err(|_| format!("invalid port in '{value}'"))?
        } else {
            default_port
        };
        return Ok((host.to_string(), port));
    }

    if value.matches(':').count() == 1 {
        let (host, port) = value.rsplit_once(':').unwrap();
        if !port.is_empty() && port.chars().all(|ch| ch.is_ascii_digit()) {
            return Ok((
                host.to_string(),
                port.parse::<u16>()
                    .map_err(|_| format!("invalid port in '{value}'"))?,
            ));
        }
    }

    Ok((value.to_string(), default_port))
}

fn find_proxy_route<'a>(host: &str, routes: &'a [ProxyRoute]) -> Option<&'a ProxyRoute> {
    let host = normalize_host(host);
    let mut best: Option<(usize, usize, &ProxyRoute)> = None;

    for (route_index, route) in routes.iter().enumerate() {
        for domain in &route.proxy_domains {
            if domain_matches(&host, domain) {
                let domain_len = domain.len();
                let replace = match best {
                    Some((best_len, best_index, _)) => {
                        domain_len > best_len || (domain_len == best_len && route_index < best_index)
                    }
                    None => true,
                };
                if replace {
                    best = Some((domain_len, route_index, route));
                }
            }
        }
    }

    best.map(|(_, _, route)| route)
}

fn domain_matches(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn parse_socket_addr(value: &str) -> Result<SocketAddr, String> {
    value
        .parse::<SocketAddr>()
        .map_err(|err| format!("invalid socket address '{value}': {err}"))
}

fn parse_positive_f64(value: &str, name: &str) -> Result<f64, String> {
    let parsed = value
        .parse::<f64>()
        .map_err(|_| format!("{name} must be a number"))?;
    if parsed <= 0.0 {
        return Err(format!("{name} must be positive"));
    }
    Ok(parsed)
}

#[derive(Debug)]
struct InstallOptions {
    bin_path: PathBuf,
    config_path: PathBuf,
    service_path: PathBuf,
    env_file: PathBuf,
    listen: String,
    upstream: String,
    force: bool,
    write_config: bool,
    write_env: bool,
    no_start: bool,
}

fn parse_install_options(args: &[String]) -> Result<InstallOptions, String> {
    let mut options = InstallOptions {
        bin_path: PathBuf::from(DEFAULT_BIN_PATH),
        config_path: PathBuf::from(DEFAULT_CONFIG_PATH),
        service_path: PathBuf::from(DEFAULT_SERVICE_PATH),
        env_file: PathBuf::from(DEFAULT_ENV_FILE),
        listen: DEFAULT_LISTEN.to_string(),
        upstream: DEFAULT_UPSTREAM.to_string(),
        force: false,
        write_config: false,
        write_env: false,
        no_start: false,
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--bin" => {
                i += 1;
                options.bin_path = PathBuf::from(value_at(args, i, "--bin")?);
            }
            "--config" => {
                i += 1;
                options.config_path = PathBuf::from(value_at(args, i, "--config")?);
            }
            "--service" => {
                i += 1;
                options.service_path = PathBuf::from(value_at(args, i, "--service")?);
            }
            "--env-file" => {
                i += 1;
                options.env_file = PathBuf::from(value_at(args, i, "--env-file")?);
            }
            "--listen" => {
                i += 1;
                options.listen = value_at(args, i, "--listen")?;
            }
            "--upstream" => {
                i += 1;
                options.upstream = value_at(args, i, "--upstream")?;
            }
            "--force" => options.force = true,
            "--write-config" => options.write_config = true,
            "--write-env" => options.write_env = true,
            "--no-start" => options.no_start = true,
            "--help" | "-h" => {
                print_install_help();
                std::process::exit(0);
            }
            other => return Err(format!("unknown install option '{other}'")),
        }
        i += 1;
    }
    Ok(options)
}

fn print_install_help() {
    println!(
        r#"USAGE:
  selective-proxy install [OPTIONS]

OPTIONS:
      --bin <PATH>          Install binary path [default: /usr/local/bin/selective-proxy]
      --config <PATH>       Config file path [default: /etc/selective-proxy/config.toml]
      --service <PATH>      systemd unit path [default: /etc/systemd/system/selective-proxy.service]
      --env-file <PATH>     Optional Codex/Cursor proxy env file [default: /root/.config/codex-cursor-proxy.env]
      --listen <ADDR>       Listen address [default: 127.0.0.1:7899]
      --upstream <URL>      Upstream HTTP proxy for default config [default: http://127.0.0.1:7890]
      --force               Replace installed binary/service
      --write-config        Overwrite config file with default config
      --write-env           Write proxy environment file for Codex/Cursor wrappers
      --no-start            Install files but do not enable/start systemd service
"#
    );
}

fn install(options: InstallOptions) -> Result<(), String> {
    ensure_root_hint();
    create_parent_dir(&options.bin_path)?;
    create_parent_dir(&options.config_path)?;
    create_parent_dir(&options.service_path)?;

    if options.bin_path.exists() && !options.force {
        return Err(format!(
            "{} already exists; pass --force to replace",
            options.bin_path.display()
        ));
    }

    let current_exe = env::current_exe().map_err(|err| format!("failed to find current executable: {err}"))?;
    fs::copy(&current_exe, &options.bin_path).map_err(|err| {
        format!(
            "failed to install binary from {} to {}: {err}",
            current_exe.display(),
            options.bin_path.display()
        )
    })?;
    set_executable(&options.bin_path)?;
    println!("installed binary: {}", options.bin_path.display());

    ensure_service_user(DEFAULT_USER, DEFAULT_GROUP);

    if options.write_config || !options.config_path.exists() {
        fs::write(&options.config_path, default_config(&options.upstream)).map_err(|err| {
            format!(
                "failed writing config {}: {err}",
                options.config_path.display()
            )
        })?;
        set_mode(&options.config_path, 0o644)?;
        println!("wrote config: {}", options.config_path.display());
    } else {
        println!("kept existing config: {}", options.config_path.display());
    }

    let unit = service_unit(&options.bin_path, &options.config_path, &options.listen);
    fs::write(&options.service_path, unit).map_err(|err| {
        format!(
            "failed writing service {}: {err}",
            options.service_path.display()
        )
    })?;
    println!("wrote service: {}", options.service_path.display());

    if options.write_env {
        create_parent_dir(&options.env_file)?;
        fs::write(&options.env_file, env_file(&options.listen)).map_err(|err| {
            format!(
                "failed writing env file {}: {err}",
                options.env_file.display()
            )
        })?;
        set_mode(&options.env_file, 0o600)?;
        println!("wrote env file: {}", options.env_file.display());
    }

    run_best_effort("systemctl", &["daemon-reload"]);
    if !options.no_start {
        run_best_effort("systemctl", &["enable", SERVICE_NAME]);
        run_best_effort("systemctl", &["restart", SERVICE_NAME]);
    }

    println!("install complete");
    Ok(())
}

fn service_unit(bin_path: &Path, config_path: &Path, listen: &str) -> String {
    format!(
        r#"[Unit]
Description=AI selective local proxy
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart={} run --config {} --listen {}
Restart=always
RestartSec=2
User={}
Group={}
NoNewPrivileges=true

[Install]
WantedBy=multi-user.target
"#,
        bin_path.display(),
        config_path.display(),
        listen,
        DEFAULT_USER,
        DEFAULT_GROUP
    )
}

fn env_file(listen: &str) -> String {
    let proxy = format!("http://{listen}");
    format!(
        r#"export HTTPS_PROXY="{proxy}"
export HTTP_PROXY="{proxy}"
export ALL_PROXY="{proxy}"
export NO_PROXY="localhost,127.0.0.1,::1"
export https_proxy="{proxy}"
export http_proxy="{proxy}"
export all_proxy="{proxy}"
export no_proxy="localhost,127.0.0.1,::1"
"#
    )
}

#[derive(Debug)]
struct UninstallOptions {
    keep_config: bool,
    keep_bin: bool,
}

fn parse_uninstall_options(args: &[String]) -> Result<UninstallOptions, String> {
    let mut options = UninstallOptions {
        keep_config: false,
        keep_bin: false,
    };
    for arg in args {
        match arg.as_str() {
            "--keep-config" => options.keep_config = true,
            "--keep-bin" => options.keep_bin = true,
            "--help" | "-h" => {
                println!(
                    "USAGE:\n  selective-proxy uninstall [--keep-config] [--keep-bin]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown uninstall option '{other}'")),
        }
    }
    Ok(options)
}

fn uninstall(options: UninstallOptions) -> Result<(), String> {
    run_best_effort("systemctl", &["disable", "--now", SERVICE_NAME]);
    if Path::new(DEFAULT_SERVICE_PATH).exists() {
        fs::remove_file(DEFAULT_SERVICE_PATH)
            .map_err(|err| format!("failed removing {DEFAULT_SERVICE_PATH}: {err}"))?;
        println!("removed {DEFAULT_SERVICE_PATH}");
    }
    run_best_effort("systemctl", &["daemon-reload"]);
    if !options.keep_bin && Path::new(DEFAULT_BIN_PATH).exists() {
        fs::remove_file(DEFAULT_BIN_PATH)
            .map_err(|err| format!("failed removing {DEFAULT_BIN_PATH}: {err}"))?;
        println!("removed {DEFAULT_BIN_PATH}");
    }
    if !options.keep_config && Path::new(DEFAULT_CONFIG_PATH).exists() {
        fs::remove_file(DEFAULT_CONFIG_PATH)
            .map_err(|err| format!("failed removing {DEFAULT_CONFIG_PATH}: {err}"))?;
        println!("removed {DEFAULT_CONFIG_PATH}");
    }
    Ok(())
}

fn status() -> Result<(), String> {
    run_interactive("systemctl", &["--no-pager", "--full", "status", SERVICE_NAME])
}

#[derive(Debug)]
struct LogsOptions {
    lines: String,
    follow: bool,
}

fn parse_logs_options(args: &[String]) -> Result<LogsOptions, String> {
    let mut lines = "80".to_string();
    let mut follow = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-n" | "--lines" => {
                i += 1;
                lines = value_at(args, i, "--lines")?;
            }
            "-f" | "--follow" => follow = true,
            "--help" | "-h" => {
                println!("USAGE:\n  selective-proxy logs [-n LINES] [-f]");
                std::process::exit(0);
            }
            other => return Err(format!("unknown logs option '{other}'")),
        }
        i += 1;
    }
    Ok(LogsOptions { lines, follow })
}

fn logs(options: LogsOptions) -> Result<(), String> {
    let mut args = vec!["-u", SERVICE_NAME, "-n", options.lines.as_str(), "--no-pager"];
    if options.follow {
        args.push("-f");
    }
    run_interactive("journalctl", &args)
}

fn reload_service() -> Result<(), String> {
    run_interactive("systemctl", &["kill", "-s", "HUP", SERVICE_NAME])
}

#[derive(Debug)]
struct TestOptions {
    listen: String,
    urls: Vec<String>,
}

fn parse_test_options(args: &[String]) -> Result<TestOptions, String> {
    let mut listen = DEFAULT_LISTEN.to_string();
    let mut urls = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--listen" => {
                i += 1;
                listen = value_at(args, i, "--listen")?;
            }
            "--help" | "-h" => {
                println!("USAGE:\n  selective-proxy test [--listen 127.0.0.1:7899] [URL ...]");
                std::process::exit(0);
            }
            value => urls.push(value.to_string()),
        }
        i += 1;
    }
    if urls.is_empty() {
        urls.push("https://api.openai.com".to_string());
        urls.push("https://example.com".to_string());
    }
    Ok(TestOptions { listen, urls })
}

fn test_proxy(options: TestOptions) -> Result<(), String> {
    let proxy = format!("http://{}", options.listen);
    for url in options.urls {
        println!("==> {url}");
        let status = ProcessCommand::new("curl")
            .args(["-svI", "--max-time", "20", "-x", &proxy, &url])
            .stderr(Stdio::inherit())
            .stdout(Stdio::inherit())
            .status()
            .map_err(|err| format!("failed to run curl: {err}"))?;
        if !status.success() {
            return Err(format!("curl failed for {url}"));
        }
    }
    Ok(())
}

fn doctor() -> Result<(), String> {
    println!("selective-proxy {VERSION}");
    println!(
        "binary: {}",
        env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "unknown".to_string())
    );
    println!("config: {DEFAULT_CONFIG_PATH}");
    let config = read_config(Path::new(DEFAULT_CONFIG_PATH))?;
    println!("config parse: ok");
    println!("routes: {}", config.routes.len());
    for (index, route) in config.routes.iter().enumerate() {
        println!(
            "route #{}: via {}:{} domains={}",
            index + 1,
            route.upstream_host,
            route.upstream_port,
            route.proxy_domains.len()
        );
    }
    println!("route api.openai.com: {}", route_label("api.openai.com", &config));
    println!("route example.com: {}", route_label("example.com", &config));

    for (index, route) in config.routes.iter().enumerate() {
        match connect(&route.upstream_host, route.upstream_port, config.connect_timeout) {
            Ok(_) => println!("upstream #{} tcp: ok", index + 1),
            Err(err) => println!("upstream #{} tcp: failed ({err})", index + 1),
        }
    }

    run_best_effort("systemctl", &["is-active", SERVICE_NAME]);
    Ok(())
}

fn route_command(args: &[String]) -> Result<(), String> {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        println!("USAGE:\n  selective-proxy route [--config PATH] <host>");
        return Ok(());
    }
    let mut config_path = PathBuf::from(DEFAULT_CONFIG_PATH);
    let mut host = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" | "-c" => {
                i += 1;
                config_path = PathBuf::from(value_at(args, i, "--config")?);
            }
            value if value.starts_with('-') => return Err(format!("unknown route option '{value}'")),
            value => host = Some(value.to_string()),
        }
        i += 1;
    }
    let host = host.ok_or_else(|| "route requires a host".to_string())?;
    let config = read_config(&config_path)?;
    println!("{}", route_label(&host, &config));
    Ok(())
}

fn route_label(host: &str, config: &RuntimeConfig) -> String {
    match find_proxy_route(host, &config.routes) {
        Some(route) => format!("proxy via {}:{}", route.upstream_host, route.upstream_port),
        None => "direct".to_string(),
    }
}

fn config_command(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str).unwrap_or("help") {
        "print" => {
            let text = fs::read_to_string(DEFAULT_CONFIG_PATH)
                .map_err(|err| format!("failed reading {DEFAULT_CONFIG_PATH}: {err}"))?;
            print!("{text}");
        }
        "default" => print!("{}", default_config(DEFAULT_UPSTREAM)),
        "path" => println!("{DEFAULT_CONFIG_PATH}"),
        "help" | "--help" | "-h" => {
            println!("USAGE:\n  selective-proxy config print|default|path");
        }
        other => return Err(format!("unknown config command '{other}'")),
    }
    Ok(())
}

fn completion_command(args: &[String]) -> Result<(), String> {
    let shell = args
        .first()
        .ok_or_else(|| "completion requires a shell: bash, zsh, fish".to_string())?;
    match shell.as_str() {
        "bash" => print_bash_completion(),
        "zsh" => print_zsh_completion(),
        "fish" => print_fish_completion(),
        other => return Err(format!("unsupported shell '{other}'")),
    }
    Ok(())
}

fn print_bash_completion() {
    println!(
        r#"_ai_selective_proxy() {{
    local cur prev words cword
    COMPREPLY=()
    cur="${{COMP_WORDS[COMP_CWORD]}}"
    prev="${{COMP_WORDS[COMP_CWORD-1]}}"
    local commands="run install uninstall status logs reload test doctor route config completion prompt usage help version"
    local shells="bash zsh fish"
    if [[ $COMP_CWORD -eq 1 ]]; then
        COMPREPLY=( $(compgen -W "$commands" -- "$cur") )
        return 0
    fi
    case "${{COMP_WORDS[1]}}" in
        run)
            COMPREPLY=( $(compgen -W "--config --listen --reload-interval --help" -- "$cur") )
            ;;
        install)
            COMPREPLY=( $(compgen -W "--bin --config --service --env-file --listen --upstream --force --write-config --write-env --no-start --help" -- "$cur") )
            ;;
        uninstall)
            COMPREPLY=( $(compgen -W "--keep-config --keep-bin --help" -- "$cur") )
            ;;
        logs)
            COMPREPLY=( $(compgen -W "--lines -n --follow -f --help" -- "$cur") )
            ;;
        config)
            COMPREPLY=( $(compgen -W "print default path help" -- "$cur") )
            ;;
        completion)
            COMPREPLY=( $(compgen -W "$shells" -- "$cur") )
            ;;
    esac
}}
complete -F _ai_selective_proxy selective-proxy
"#
    );
}

fn print_zsh_completion() {
    println!(
        "{}",
        r#"#compdef selective-proxy

_ai_selective_proxy() {
  local -a commands
  commands=(
    'run:run the local proxy'
    'install:install binary and service'
    'uninstall:remove service'
    'status:show service status'
    'logs:show service logs'
    'reload:reload config'
    'test:test proxy with curl'
    'doctor:health checks'
    'route:show route decision'
    'config:config helpers'
    'completion:print completion'
    'prompt:print maintenance prompt'
    'usage:show usage'
    'help:show help'
    'version:show version'
  )
  _describe 'command' commands
}

_ai_selective_proxy "$@"
"#
    );
}

fn print_fish_completion() {
    println!(
        r#"complete -c selective-proxy -f
complete -c selective-proxy -n "__fish_use_subcommand" -a "run install uninstall status logs reload test doctor route config completion prompt usage help version"
complete -c selective-proxy -n "__fish_seen_subcommand_from run" -l config -r
complete -c selective-proxy -n "__fish_seen_subcommand_from run" -l listen -r
complete -c selective-proxy -n "__fish_seen_subcommand_from run" -l reload-interval -r
complete -c selective-proxy -n "__fish_seen_subcommand_from install" -l bin -r
complete -c selective-proxy -n "__fish_seen_subcommand_from install" -l config -r
complete -c selective-proxy -n "__fish_seen_subcommand_from install" -l service -r
complete -c selective-proxy -n "__fish_seen_subcommand_from install" -l env-file -r
complete -c selective-proxy -n "__fish_seen_subcommand_from install" -l listen -r
complete -c selective-proxy -n "__fish_seen_subcommand_from install" -l upstream -r
complete -c selective-proxy -n "__fish_seen_subcommand_from install" -l force
complete -c selective-proxy -n "__fish_seen_subcommand_from install" -l write-config
complete -c selective-proxy -n "__fish_seen_subcommand_from install" -l write-env
complete -c selective-proxy -n "__fish_seen_subcommand_from completion" -a "bash zsh fish"
"#
    );
}

fn print_prompt() {
    println!(
        r#"维护提示词：

你正在维护 selective-proxy。目标是让 Codex/Cursor 通过 http://127.0.0.1:7899 访问网络：
- OpenAI/Cursor 相关域名按 [[proxy_routes]] 走对应 upstream_proxy
- 其他域名直连
- 修改 /etc/selective-proxy/config.toml 后应热加载，新连接生效，已有连接不打断
- 若需要立即重载，运行 systemctl kill -s HUP selective-proxy.service
- 验证命令：
  selective-proxy doctor
  selective-proxy route api.openai.com
  selective-proxy route example.com
  selective-proxy test
  journalctl -u selective-proxy.service -n 80 --no-pager

不要把 HTTP_PROXY/HTTPS_PROXY 全局写回 /etc/environment；只让 Codex/Cursor wrapper 使用 127.0.0.1:7899。
"#
    );
}

fn ensure_root_hint() {
    #[cfg(unix)]
    {
        if ProcessCommand::new("id")
            .arg("-u")
            .output()
            .ok()
            .and_then(|out| String::from_utf8(out.stdout).ok())
            .map(|uid| uid.trim() != "0")
            .unwrap_or(false)
        {
            eprintln!("warning: install normally requires root privileges");
        }
    }
}

fn ensure_service_user(user: &str, group: &str) {
    if !command_success("getent", &["group", group]) {
        run_best_effort("groupadd", &["--system", group]);
    }
    if !command_success("getent", &["passwd", user]) {
        run_best_effort(
            "useradd",
            &[
                "--system",
                "--gid",
                group,
                "--home-dir",
                "/nonexistent",
                "--shell",
                "/usr/sbin/nologin",
                user,
            ],
        );
    }
}

fn command_success(cmd: &str, args: &[&str]) -> bool {
    ProcessCommand::new(cmd)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn run_best_effort(cmd: &str, args: &[&str]) {
    match ProcessCommand::new(cmd).args(args).status() {
        Ok(status) if status.success() => {}
        Ok(status) => eprintln!("warning: {cmd} {:?} exited with {status}", args),
        Err(err) => eprintln!("warning: failed to run {cmd}: {err}"),
    }
}

fn run_interactive(cmd: &str, args: &[&str]) -> Result<(), String> {
    let status = ProcessCommand::new(cmd)
        .args(args)
        .status()
        .map_err(|err| format!("failed to run {cmd}: {err}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{cmd} exited with {status}"))
    }
}

fn create_parent_dir(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("failed creating directory {}: {err}", parent.display()))?;
        #[cfg(unix)]
        if parent.starts_with("/etc/selective-proxy") || parent == Path::new("/etc/selective-proxy") {
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o755));
        }
    }
    Ok(())
}

fn set_executable(path: &Path) -> Result<(), String> {
    set_mode(path, 0o755)
}

fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    #[cfg(unix)]
    {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|err| format!("failed setting mode on {}: {err}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
    Ok(())
}

fn value_at(args: &[String], index: usize, name: &str) -> Result<String, String> {
    args.get(index)
        .cloned()
        .ok_or_else(|| format!("{name} requires a value"))
}

fn log_info(message: &str) {
    eprintln!("INFO {message}");
}

fn log_warn(message: &str) {
    eprintln!("WARN {message}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_legacy_single_proxy_config() {
        let config = parse_config(
            r#"
upstream_proxy = "http://127.0.0.1:7890"
connect_timeout_secs = 5
proxy_domains = ["openai.com", "chatgpt.com"]
"#,
        )
        .expect("legacy config should parse");

        assert_eq!(config.routes.len(), 1);
        assert_eq!(config.routes[0].upstream_host, "127.0.0.1");
        assert_eq!(config.routes[0].upstream_port, 7890);
        assert!(find_proxy_route("api.openai.com", &config.routes).is_some());
        assert!(find_proxy_route("example.com", &config.routes).is_none());
    }

    #[test]
    fn parses_multiple_proxy_routes() {
        let config = parse_config(
            r#"
connect_timeout_secs = 5

[[proxy_routes]]
upstream_proxy = "http://127.0.0.1:7890"
proxy_domains = ["openai.com", "chatgpt.com"]

[[proxy_routes]]
upstream_proxy = "http://127.0.0.1:7891"
proxy_domains = ["anthropic.com", "claude.ai"]
"#,
        )
        .expect("multi-route config should parse");

        let openai = find_proxy_route("api.openai.com", &config.routes).unwrap();
        let anthropic = find_proxy_route("console.anthropic.com", &config.routes).unwrap();
        assert_eq!(openai.upstream_port, 7890);
        assert_eq!(anthropic.upstream_port, 7891);
        assert!(find_proxy_route("example.com", &config.routes).is_none());
    }

    #[test]
    fn longest_domain_suffix_wins() {
        let config = parse_config(
            r#"
[[proxy_routes]]
upstream_proxy = "http://127.0.0.1:7890"
proxy_domains = ["openai.com"]

[[proxy_routes]]
upstream_proxy = "http://127.0.0.1:7891"
proxy_domains = ["api.openai.com"]
"#,
        )
        .expect("config should parse");

        let route = find_proxy_route("api.openai.com", &config.routes).unwrap();
        assert_eq!(route.upstream_port, 7891);
    }
}
