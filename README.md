# selective-proxy

Single-binary local HTTP proxy for Codex/Cursor selective routing.

## Build With Docker

```bash
docker build --output type=local,dest=dist .
file dist/selective-proxy
```

## Install

```bash
sudo ./dist/selective-proxy install --force --write-env
systemctl status selective-proxy.service --no-pager
```

## Usage

```bash
selective-proxy run --config /etc/selective-proxy/config.toml --listen 127.0.0.1:7899
selective-proxy status
selective-proxy logs -n 80
selective-proxy reload
selective-proxy doctor
selective-proxy test
selective-proxy route api.openai.com
selective-proxy route example.com
selective-proxy config print
selective-proxy config default
selective-proxy prompt
```

## Multi-Proxy Routing

`proxy_domains` supports domain suffix matching. Use multiple `[[proxy_routes]]`
blocks to send different domains through different upstream HTTP proxies. The
most specific matching domain wins.

```toml
connect_timeout_secs = 10

[[proxy_routes]]
upstream_proxy = "http://127.0.0.1:7890"
proxy_domains = [
  "openai.com",
  "chatgpt.com",
]

[[proxy_routes]]
upstream_proxy = "http://127.0.0.1:7891"
proxy_domains = [
  "api.openai.com",
  "anthropic.com",
  "claude.ai",
]
```

The old single-proxy config remains supported:

```toml
upstream_proxy = "http://127.0.0.1:7890"
proxy_domains = ["openai.com", "chatgpt.com"]
```

`selective-proxy route <host>` prints the selected upstream, for example
`proxy via 127.0.0.1:7891`, or `direct` when no rule matches.

## Completion

```bash
sudo selective-proxy completion bash > /etc/bash_completion.d/selective-proxy
selective-proxy completion zsh > "${fpath[1]}/_selective-proxy"
mkdir -p ~/.config/fish/completions
selective-proxy completion fish > ~/.config/fish/completions/selective-proxy.fish
```

## Uninstall

```bash
sudo selective-proxy uninstall --keep-config
```
