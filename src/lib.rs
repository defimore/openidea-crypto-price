//! Crypto Price —— 把加密货币价格放进 OpenIDEA 状态栏。
//!
//! 行情由公开报价接口提供，不需要 API Key，也不收集任何用户信息。
//!
//! 驱动方式：
//! - `on-startup-finished`：IDE 就绪后立刻拉第一次；
//! - `host::schedule` 的毫秒级定时器：按 `refresh_secs` 自调度，最短 5 秒；
//! - `on-schedule:60`：心跳，负责在 60 秒内让设置变更生效、并在定时器丢失时重新装填
//!   （`on-schedule` 本身最短 60 秒，做不到 5 秒级，所以只在必要时兜底）。

use openidea_plugin::{
    Context, Error, Event, HttpRequest, Invocation, NotificationLevel, Plugin, StatusItem, host,
    register_plugin,
};

/// 状态栏条目的 id，必须和 plugin.toml 里 `[[contributes.statusBar]]` 的 id 一致。
const STATUS_ID: &str = "crypto-price";
/// 自调度定时器的 id（`host::schedule` 用同一 id 重装会替换上一个，不会堆积）。
const TIMER_ID: &str = "crypto-price-poll";
/// 首次拉取的延迟：`host::schedule` 允许的最小值。
const FIRST_TICK_MS: u32 = 250;
/// `on-schedule` 心跳的周期，同时也是"定时器丢了"的判定刻度。
const HEARTBEAT_SECS: u64 = 60;
/// 刷新间隔下限。
const MIN_REFRESH_SECS: u64 = 5;
/// 刷新间隔上限。
const MAX_REFRESH_SECS: u64 = 3600;
/// 状态栏最多展示几个交易对，其余折叠成 `+N`（悬停提示里能看到全部）。
const MAX_SHOWN: usize = 5;
/// 小数位数上限。
const MAX_DECIMALS: usize = 8;
/// 小数位数为 0 时按价格量级自动选择。
const DEFAULT_DECIMALS: usize = 0;

const DEFAULT_SYMBOLS: &str = "BTCUSDT, ETHUSDT";
/// 行情主机，固定值，不设为可配项。
const DATA_HOST: &str = "data-api.binance.vision";
/// 判定"已经是交易对"的计价货币后缀；不匹配的裸资产（BTC）会补成 BTCUSDT。
const QUOTE_SUFFIXES: [&str; 6] = ["USDT", "USDC", "FDUSD", "BTC", "ETH", "BNB"];

#[derive(Clone, Debug, Default, PartialEq)]
struct Quote {
    /// 原始交易对，如 `BTCUSDT`。
    symbol: String,
    price: f64,
    /// 24 小时涨跌幅，单位是百分比。
    change_24h: Option<f64>,
}

struct Config {
    symbols: Vec<String>,
    refresh_secs: u64,
    show_change: bool,
    /// 小数位数，0 表示按价格量级自动选择。
    decimals: usize,
}

impl Config {
    /// 用于判断"请求内容变了"的指纹（交易对与涨跌幅开关）。
    ///
    /// 刻意不含 `refresh_secs`：间隔变了不需要重新请求，只需要把定时器按新值重装
    /// （见 `CryptoPrice::armed_ms`）。
    fn signature(&self) -> String {
        format!("{}|{}", self.symbols.join(","), self.show_change)
    }

    /// 定时器该等多少毫秒。
    fn refresh_ms(&self) -> u32 {
        (self.refresh_secs * 1000) as u32
    }
}

#[derive(Default)]
struct CryptoPrice {
    /// 上次请求时的设置指纹（只包含影响请求内容的项）。
    signature: String,
    quotes: Vec<Quote>,
    error: Option<String>,
    /// 距上次定时器触发经过了几个心跳（用于发现定时器链断掉）。
    missed: u32,
    /// 当前已绘制的小数位数，用于发现"只改了显示设置"的变化。
    shown_decimals: usize,
    /// 当前已经排队的定时器延迟（毫秒）。
    ///
    /// 定时器一旦装填就按旧延迟走，改了 `refresh_secs` 不会自动生效，
    /// 所以心跳要拿它和当前设置比一比，不一致才重装——
    /// 既保证"改间隔在下一次心跳内生效"，又不会把没变的长间隔一直往后推。
    armed_ms: u32,
}


impl CryptoPrice {
    /// 拉一次行情并重绘状态栏。`notify_error` 只在用户主动刷新时打开，避免定时失败刷屏。
    fn load(&mut self, cfg: &Config, notify_error: bool) {
        self.signature = cfg.signature();
        self.shown_decimals = cfg.decimals;
        match fetch_quotes(cfg) {
            Ok(quotes) => {
                self.quotes = quotes;
                self.error = None;
            }
            Err(message) => {
                if notify_error {
                    host::notify(NotificationLevel::Warning, "Crypto Price", &message);
                }
                // 保留上次成功的价格，状态栏继续有数可看。
                self.error = Some(message);
            }
        }
        self.paint(cfg);
    }

    /// 把当前状态写进状态栏条目。
    fn paint(&self, cfg: &Config) {
        let text = status_text(cfg, &self.quotes, self.error.is_some());
        let tooltip = self.tooltip(cfg);
        host::set_status_item(
            STATUS_ID,
            &StatusItem {
                text,
                tooltip: Some(tooltip),
                command: Some("refresh".to_owned()),
            },
        );
    }

    fn tooltip(&self, cfg: &Config) -> String {
        let mut lines = Vec::new();
        for quote in &self.quotes {
            let mut line = format!(
                "{}  {}",
                quote.symbol,
                format_price(quote.price, cfg.decimals)
            );
            if let Some(change) = quote.change_24h {
                line.push_str(&format!("  ({:+.2}% / 24h)", change));
            }
            lines.push(line);
        }
        if lines.is_empty() {
            lines.push(format!("交易对：{}", cfg.symbols.join(", ")));
        }
        if let Some(error) = &self.error {
            lines.push(format!("上次请求失败：{error}"));
        }
        lines.push(format!(
            "每 {} 秒刷新 · 点击立即刷新",
            cfg.refresh_secs
        ));
        lines.join("\n")
    }

    /// 装填定时器：同一 id 会替换掉上一个，不会堆积。
    fn rearm(&mut self, cfg: &Config) {
        // 失败只可能是参数越界（本插件 5–3600 秒，不会越界）；真失败时下个心跳还会重试。
        let _ = host::schedule(TIMER_ID, cfg.refresh_ms());
        self.armed_ms = cfg.refresh_ms();
        self.missed = 0;
    }

    /// 定时器到点：拉一次，然后按当前设置重新装填。
    fn on_timer(&mut self) {
        let cfg = config();
        self.load(&cfg, false);
        self.rearm(&cfg);
    }

    /// 60 秒心跳：设置变更立即生效；否则只在定时器链明显断掉时兜底重装。
    ///
    /// 心跳必须"不打扰"正常运行：每次都重装会把间隔 ≥ 60 秒的定时器一直往后推，
    /// 那样 300 秒的间隔就永远等不到触发。所以只有"真的变了"才动手：
    /// 请求内容变了就拉一次，只是间隔变了就按新间隔重装，其余情况只数心跳。
    fn on_heartbeat(&mut self) {
        let cfg = config();
        self.missed += 1;
        if cfg.signature() != self.signature {
            self.load(&cfg, false);
            self.rearm(&cfg);
            return;
        }
        // 只改了小数位数：不必重新请求，重绘一次即可。
        if cfg.decimals != self.shown_decimals {
            self.shown_decimals = cfg.decimals;
            self.paint(&cfg);
        }
        // 只改了刷新间隔：已经排队的定时器还按旧延迟走，必须重装一次。
        // 不重新请求——重装后下一次触发就落在新的间隔上（3600 改成 5 就是 5 秒后）。
        if cfg.refresh_ms() != self.armed_ms {
            self.rearm(&cfg);
            self.paint(&cfg); // 提示里的"每 N 秒刷新"跟着更新
            return;
        }
        // 间隔 + 180 秒内一次都没触发，就认为链断了（正常情况定时器每 refresh_secs 触发并清零）。
        // 阈值按"实际装填的延迟"算，而不是当前设置——两者若不一致，说明上面刚重装过。
        let armed_secs = u64::from(self.armed_ms).div_ceil(1000);
        if (self.missed as u64) * HEARTBEAT_SECS >= armed_secs + 180 {
            self.load(&cfg, false);
            self.rearm(&cfg);
        }
    }
}

impl Plugin for CryptoPrice {
    fn activate(&mut self, _ctx: &Context) -> Result<(), Error> {
        // 不在这里直接请求：定时器链可能还在（被空闲回收后定时器仍然保留），
        // 直接拉一次会让长间隔退化成每次激活都拉。这里只把链尽快接上（250ms 后触发）。
        let cfg = config();
        // 刚读到的设置就是"当前设置"，作为心跳判断变更的基线。
        self.signature = cfg.signature();
        self.shown_decimals = cfg.decimals;
        let _ = host::schedule(TIMER_ID, FIRST_TICK_MS);
        self.armed_ms = FIRST_TICK_MS;
        Ok(())
    }

    fn run_command(
        &mut self,
        id: &str,
        _ctx: &Invocation,
        _arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        match id {
            "refresh" => {
                let cfg = config();
                self.load(&cfg, true);
                // 手动刷新后重新计时，避免紧接着又被定时器打一次。
                self.rearm(&cfg);
                match &self.error {
                    None => Ok(Some(format!(
                        "已刷新 {} 个交易对",
                        self.quotes.len()
                    ))),
                    Some(message) => Err(Error::Failed(message.clone())),
                }
            }
            "settings" => {
                host::open_settings(None)?;
                Ok(None)
            }
            other => Err(Error::NotFound(format!("command {other}"))),
        }
    }

    fn handle_events(&mut self, events: &[Event], _ctx: &Invocation) {
        for event in events {
            match event {
                Event::Timer(id) if id == TIMER_ID => self.on_timer(),
                Event::Scheduled => self.on_heartbeat(),
                _ => {}
            }
        }
    }
}

fn config() -> Config {
    let raw = host::setting_string("symbols").unwrap_or_default();
    let mut symbols = normalize_symbols(&raw);
    if symbols.is_empty() {
        symbols = normalize_symbols(DEFAULT_SYMBOLS);
    }

    Config {
        symbols,
        refresh_secs: clamp_refresh_secs(host::setting_number("refresh_secs").unwrap_or(30.0)),
        show_change: host::setting_bool("show_change").unwrap_or(true),
        decimals: clamp_decimals(host::setting_number("decimals").unwrap_or(0.0)),
    }
}

/// 设置里的滑块已经限了 5–3600，这里再夹一次，防止手改配置文件写出越界值。
fn clamp_refresh_secs(secs: f64) -> u64 {
    if !secs.is_finite() {
        return 30;
    }
    (secs.round() as i64).clamp(MIN_REFRESH_SECS as i64, MAX_REFRESH_SECS as i64) as u64
}

/// 0 表示自动，1–8 表示固定位数。
fn clamp_decimals(value: f64) -> usize {
    if !value.is_finite() {
        return DEFAULT_DECIMALS;
    }
    (value.round() as i64).clamp(0, MAX_DECIMALS as i64) as usize
}

/// 把 "btc, eth/usdt, BTCUSDT" 这类输入整理成去重的大写交易对列表。
fn normalize_symbols(raw: &str) -> Vec<String> {
    let mut symbols: Vec<String> = Vec::new();
    for part in raw.split([',', ';', ' ', '\t', '\n', '\r']) {
        let token = part.trim().to_ascii_uppercase().replace('/', "");
        if token.is_empty() {
            continue;
        }
        let symbol = as_pair(&token);
        if !symbols.contains(&symbol) {
            symbols.push(symbol);
        }
    }
    symbols
}

/// 裸资产补上默认计价货币，已经是交易对的保持不变。
fn as_pair(token: &str) -> String {
    for quote in QUOTE_SUFFIXES {
        if token.len() > quote.len() && token.ends_with(quote) {
            return token.to_owned();
        }
    }
    format!("{token}USDT")
}

/// 状态栏显示的短名称：BTCUSDT → BTC。
fn display_symbol(symbol: &str) -> &str {
    let mut best = symbol;
    for quote in QUOTE_SUFFIXES {
        if symbol.len() > quote.len() && symbol.ends_with(quote) {
            let head = &symbol[..symbol.len() - quote.len()];
            if head.len() < best.len() {
                best = head;
            }
        }
    }
    best
}

fn ticker_url(symbols: &[String]) -> String {
    let list = symbols
        .iter()
        .map(|symbol| format!("\"{symbol}\""))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "https://{DATA_HOST}/api/v3/ticker/24hr?symbols={}",
        percent_encode(&format!("[{list}]"))
    )
}

/// 最小化的百分号编码，只放开 RFC 3986 的 unreserved 字符。
fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn fetch_quotes(cfg: &Config) -> Result<Vec<Quote>, String> {
    // 超时必须小于宿主的 5 秒事件上限（Limits::timeout，命令/事件/激活共用），
    // 而 SDK 的 fetch 默认是 30 秒：请求没回来就会被宿主判成插件崩溃，
    // 连续几次后整个会话停用该插件。4 秒留出余量，超时按普通失败处理。
    let request = HttpRequest {
        timeout_ms: Some(4_000),
        ..HttpRequest::get(&ticker_url(&cfg.symbols)).header("Accept", "application/json")
    };
    let response = host::fetch(&request).map_err(describe_error)?;
    if response.status != 200 {
        return Err(format!("行情接口返回 HTTP {}", response.status));
    }
    parse_quotes(&response.text(), &cfg.symbols)
}

fn describe_error(error: Error) -> String {
    match error {
        Error::Denied(capability) => format!(
            "没有 {capability} 授权：设置 › 插件 › Crypto Price › 查看权限… 里允许后重试"
        ),
        other => other.to_string(),
    }
}

/// 解析 `/api/v3/ticker/24hr` 的结果（单对象或多对象数组都接受），按请求顺序返回。
fn parse_quotes(body: &str, wanted: &[String]) -> Result<Vec<Quote>, String> {
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("行情返回的 JSON 无法解析：{e}"))?;

    let items: Vec<&serde_json::Value> = match &value {
        serde_json::Value::Array(items) => items.iter().collect(),
        serde_json::Value::Object(_) => vec![&value],
        _ => return Err("行情返回的结构不是预期的对象或数组".to_owned()),
    };

    let mut parsed: Vec<Quote> = Vec::new();
    for item in items {
        let symbol = item
            .get("symbol")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_ascii_uppercase();
        if symbol.is_empty() {
            continue;
        }
        let price = ["lastPrice", "price"]
            .iter()
            .find_map(|key| item.get(*key).and_then(|v| v.as_str()))
            .and_then(|raw| raw.parse::<f64>().ok());
        let Some(price) = price else { continue };
        parsed.push(Quote {
            symbol,
            price,
            change_24h: item
                .get("priceChangePercent")
                .and_then(|v| v.as_str())
                .and_then(|raw| raw.parse::<f64>().ok()),
        });
    }

    // 按用户配置的顺序排列，接口没返回的交易对直接跳过。
    let mut ordered = Vec::with_capacity(parsed.len());
    for symbol in wanted {
        if let Some(quote) = parsed.iter().find(|quote| &quote.symbol == symbol) {
            ordered.push(quote.clone());
        }
    }
    if ordered.is_empty() {
        return Err("行情返回里没有找到配置的交易对，检查一下交易对写法".to_owned());
    }
    Ok(ordered)
}

fn status_text(cfg: &Config, quotes: &[Quote], stale: bool) -> String {
    if quotes.is_empty() {
        return if stale { "₿ ⚠".to_owned() } else { "₿ …".to_owned() };
    }

    let mut parts = Vec::new();
    for quote in quotes.iter().take(MAX_SHOWN) {
        let mut part = format!(
            "{} {}",
            display_symbol(&quote.symbol),
            format_price(quote.price, cfg.decimals)
        );
        if cfg.show_change {
            if let Some(change) = quote.change_24h {
                part.push_str(&format!(" {change:+.2}%"));
            }
        }
        parts.push(part);
    }
    if quotes.len() > MAX_SHOWN {
        parts.push(format!("+{}", quotes.len() - MAX_SHOWN));
    }
    let mut text = parts.join(" | ");
    if stale {
        text.push_str(" ⚠");
    }
    text
}

/// 格式化价格。`decimals` 为 0 时按量级自动选位数并去掉尾部的 0，
/// 大于 0 时固定该位数（不裁剪，方便对齐观察）。
fn format_price(price: f64, decimals: usize) -> String {
    if !price.is_finite() {
        return "—".to_owned();
    }
    if decimals > 0 {
        let decimals = decimals.min(MAX_DECIMALS);
        return group_digits(&format!("{price:.decimals$}"));
    }
    let magnitude = price.abs();
    let auto = if magnitude >= 100.0 {
        2
    } else if magnitude >= 1.0 {
        4
    } else if magnitude >= 0.01 {
        6
    } else {
        8
    };
    let raw = format!("{price:.auto$}");
    group_digits(&trim_zeros(&raw))
}

/// 去掉小数部分多余的 0：3410.1200 → 3410.12，97120.00 → 97120。
fn trim_zeros(value: &str) -> String {
    if !value.contains('.') {
        return value.to_owned();
    }
    value
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

fn group_digits(value: &str) -> String {
    let (integer, fraction) = match value.split_once('.') {
        Some((integer, fraction)) => (integer, Some(fraction)),
        None => (value, None),
    };
    let (sign, digits) = match integer.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", integer),
    };

    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }

    let mut out = String::with_capacity(grouped.len() + 2);
    out.push_str(sign);
    out.push_str(&grouped);
    if let Some(fraction) = fraction {
        out.push('.');
        out.push_str(fraction);
    }
    out
}

register_plugin!(CryptoPrice);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_assets_become_usdt_pairs() {
        assert_eq!(normalize_symbols("btc"), vec!["BTCUSDT"]);
        assert_eq!(normalize_symbols("BTC"), vec!["BTCUSDT"]);
        assert_eq!(normalize_symbols("eth/usdt"), vec!["ETHUSDT"]);
        assert_eq!(normalize_symbols("bnb btc"), vec!["BNBUSDT", "BTCUSDT"]);
    }

    #[test]
    fn pairs_are_kept_as_written_and_deduped() {
        assert_eq!(
            normalize_symbols("btcusdt, BTCUSDT , solusdt"),
            vec!["BTCUSDT", "SOLUSDT"]
        );
        assert_eq!(
            normalize_symbols("ethbtc"),
            vec!["ETHBTC"],
            "计价货币是 BTC 时不能补成 ETHBTCUSDT"
        );
    }

    #[test]
    fn symbol_count_is_uncapped() {
        let raw = "a,b,c,d,e,f,g,h,i,j";
        assert_eq!(normalize_symbols(raw).len(), 10);
        // 重复项仍然去重
        let dup = "btc,btc,btc,eth";
        assert_eq!(normalize_symbols(dup), vec!["BTCUSDT", "ETHUSDT"]);
    }

    #[test]
    fn display_strips_the_quote_currency() {
        assert_eq!(display_symbol("BTCUSDT"), "BTC");
        assert_eq!(display_symbol("ETHBTC"), "ETH");
        assert_eq!(display_symbol("SOLUSDC"), "SOL");
    }

    #[test]
    fn url_encodes_the_symbol_array() {
        let url = ticker_url(&["BTCUSDT".into(), "ETHUSDT".into()]);
        assert_eq!(
            url,
            "https://data-api.binance.vision/api/v3/ticker/24hr?symbols=%5B%22BTCUSDT%22%2C%22ETHUSDT%22%5D"
        );
    }

    #[test]
    fn parses_an_array_in_the_requested_order() {
        let body = r#"[
            {"symbol":"ETHUSDT","lastPrice":"3410.12","priceChangePercent":"-0.86"},
            {"symbol":"BTCUSDT","lastPrice":"97120.45000000","priceChangePercent":"1.24"}
        ]"#;
        let wanted = vec!["BTCUSDT".to_owned(), "ETHUSDT".to_owned()];
        let quotes = parse_quotes(body, &wanted).unwrap();
        assert_eq!(quotes.len(), 2);
        assert_eq!(quotes[0].symbol, "BTCUSDT");
        assert_eq!(quotes[0].price, 97_120.45);
        assert_eq!(quotes[0].change_24h, Some(1.24));
        assert_eq!(quotes[1].symbol, "ETHUSDT");
    }

    #[test]
    fn parses_a_single_object_and_reports_unknown_symbols() {
        let body = r#"{"symbol":"BTCUSDT","lastPrice":"97120.45"}"#;
        let quotes = parse_quotes(body, &["BTCUSDT".to_owned()]).unwrap();
        assert_eq!(quotes.len(), 1);
        assert_eq!(quotes[0].change_24h, None);

        let error = parse_quotes(body, &["SOLUSDT".to_owned()]).unwrap_err();
        assert!(error.contains("没有找到"));
    }

    #[test]
    fn formats_prices_with_grouping_and_trimmed_zeros() {
        assert_eq!(format_price(97_120.45, 0), "97,120.45");
        assert_eq!(format_price(97120.0, 0), "97,120");
        assert_eq!(format_price(3410.1200, 0), "3,410.12");
        assert_eq!(format_price(0.00001234, 0), "0.00001234");
        assert_eq!(format_price(1.5, 0), "1.5");
        assert_eq!(format_price(-1234.5, 0), "-1,234.5");
        assert_eq!(format_price(f64::NAN, 0), "—");
    }

    #[test]
    fn fixed_decimals_are_padded_and_clamped() {
        assert_eq!(format_price(97_120.45, 2), "97,120.45");
        assert_eq!(format_price(97_120.0, 2), "97,120.00");
        assert_eq!(format_price(1.5, 4), "1.5000");
        assert_eq!(format_price(0.00001234, 6), "0.000012");
        assert_eq!(format_price(0.00001234, 99), "0.00001234", "超过上限按 8 位算");
    }

    fn sample_config(show_change: bool, refresh_secs: u64) -> Config {
        Config {
            symbols: vec!["BTCUSDT".into()],
            refresh_secs,
            show_change,
            decimals: DEFAULT_DECIMALS,
        }
    }

    #[test]
    fn status_text_separates_symbols_with_pipes() {
        let cfg = sample_config(true, 30);
        let quote = |symbol: &str, price: f64, change: f64| Quote {
            symbol: symbol.into(),
            price,
            change_24h: Some(change),
        };
        let quotes = vec![
            quote("BTCUSDT", 97_120.45, 1.24),
            quote("ETHUSDT", 3410.12, -0.86),
            quote("SOLUSDT", 148.2, 3.1),
        ];
        assert_eq!(
            status_text(&cfg, &quotes, false),
            "BTC 97,120.45 +1.24% | ETH 3,410.12 -0.86% | SOL 148.2 +3.10%"
        );

        let no_change = sample_config(false, 30);
        assert_eq!(
            status_text(&no_change, &quotes[..1], true),
            "BTC 97,120.45 ⚠"
        );
        assert_eq!(status_text(&no_change, &[], true), "₿ ⚠");
    }

    #[test]
    fn status_text_folds_beyond_the_visible_limit() {
        let cfg = sample_config(false, 30);
        let quotes: Vec<Quote> = (0..7)
            .map(|i| Quote {
                symbol: format!("C{}USDT", i),
                price: 100.0 + i as f64,
                change_24h: None,
            })
            .collect();
        let text = status_text(&cfg, &quotes, false);
        assert_eq!(text.matches(" | ").count(), MAX_SHOWN, "可见项 + 折叠项");
        assert!(text.ends_with("| +2"), "7 个里显示 {MAX_SHOWN} 个，其余折叠：{text}");
    }

    #[test]
    fn decimals_are_clamped_to_the_supported_range() {
        assert_eq!(clamp_decimals(0.0), 0);
        assert_eq!(clamp_decimals(2.0), 2);
        assert_eq!(clamp_decimals(8.0), 8);
        assert_eq!(clamp_decimals(-1.0), 0);
        assert_eq!(clamp_decimals(20.0), MAX_DECIMALS);
        assert_eq!(clamp_decimals(f64::NAN), DEFAULT_DECIMALS);
    }

    #[test]
    fn refresh_interval_is_clamped_to_the_supported_range() {
        assert_eq!(clamp_refresh_secs(5.0), 5);
        assert_eq!(clamp_refresh_secs(30.0), 30);
        assert_eq!(clamp_refresh_secs(3600.0), 3600);
        assert_eq!(clamp_refresh_secs(0.0), 5, "低于下限按 5 秒算");
        assert_eq!(clamp_refresh_secs(1.0), 5);
        assert_eq!(clamp_refresh_secs(86_400.0), 3600, "高于上限按 3600 秒算");
        assert_eq!(clamp_refresh_secs(f64::NAN), 30, "脏值回落到默认 30 秒");
        assert_eq!(clamp_refresh_secs(f64::INFINITY), 30);
    }

    #[test]
    fn refresh_interval_maps_to_timer_milliseconds() {
        assert_eq!(sample_config(true, 5).refresh_ms(), 5_000);
        assert_eq!(sample_config(true, 30).refresh_ms(), 30_000);
        assert_eq!(sample_config(true, 3600).refresh_ms(), 3_600_000);
    }

    // ---- 下面是跑真实生命周期（activate / 定时器 / 心跳）的测试 ----
    //
    // 用 SDK 自带的 MockHost：设置、`host::schedule` 排队的定时器、`fetch` 的返回
    // 都能被观察，所以"改了间隔到底有没有重装定时器"这类问题可以直接断言，
    // 不用只测纯函数。

    use openidea_plugin::mock::MockHost;
    use openidea_plugin::{HttpResponse, Plugin};

    const TICKER_BODY: &str =
        r#"[{"symbol":"BTCUSDT","lastPrice":"97120.45","priceChangePercent":"1.24"}]"#;

    /// 装一个能成功返回行情的 MockHost，设置按参数写好；返回后所有 `host::` 调用都作用在它上面。
    fn mock_host(refresh_secs: u64) -> MockHost {
        let host = MockHost::install().with_capabilities(&["net:data-api.binance.vision"]);
        host.set_setting("symbols", "\"BTCUSDT\"");
        host.set_setting("refresh_secs", &refresh_secs.to_string());
        host.set_setting("show_change", "true");
        host.set_setting("decimals", "0");
        host.on_fetch(|_| {
            Ok(HttpResponse { status: 200, headers: Vec::new(), body: TICKER_BODY.as_bytes().to_vec() })
        });
        host
    }

    /// 走一遍 activate + 第一个 tick，让插件停在"定时器已按 refresh_secs 装填"的状态。
    fn start(host: &MockHost) -> CryptoPrice {
        let mut plugin = CryptoPrice::default();
        plugin.activate(&host.context("zry.crypto-price")).unwrap();
        let tick = host.fire_timer(TIMER_ID).expect("activate 会装一个首 tick");
        plugin.handle_events(&[tick], &host.invocation());
        plugin
    }

    fn armed(host: &MockHost) -> Option<u32> {
        host.timers().get(TIMER_ID).copied()
    }

    #[test]
    fn shortening_the_interval_rearms_the_timer_on_the_next_heartbeat() {
        let host = mock_host(3600);
        let mut plugin = start(&host);
        assert_eq!(armed(&host), Some(3_600_000), "首 tick 后按 3600 秒装填");
        assert_eq!(host.requests().len(), 1);

        // 只改间隔，交易对和显示设置都不动。
        host.set_setting("refresh_secs", "5");
        plugin.handle_events(&[Event::Scheduled], &host.invocation());

        assert_eq!(armed(&host), Some(5_000), "心跳必须按新间隔重装，而不是留着一小时的旧定时器");
        assert_eq!(host.requests().len(), 1, "只是间隔变了，不必额外请求一次");
        let item = host.status_items().get(STATUS_ID).cloned().expect("状态栏条目");
        assert!(
            item.tooltip.unwrap_or_default().contains("每 5 秒刷新"),
            "提示里的间隔也要跟着改"
        );
    }

    #[test]
    fn lengthening_the_interval_rearms_the_timer_on_the_next_heartbeat() {
        let host = mock_host(5);
        let mut plugin = start(&host);
        assert_eq!(armed(&host), Some(5_000));

        host.set_setting("refresh_secs", "300");
        plugin.handle_events(&[Event::Scheduled], &host.invocation());
        assert_eq!(armed(&host), Some(300_000));
    }

    #[test]
    fn an_unchanged_long_interval_is_not_rearmed_or_refetched_by_heartbeats() {
        let host = mock_host(300);
        let mut plugin = start(&host);
        assert_eq!(armed(&host), Some(300_000));

        // 连续 3 个心跳（180 秒）都没等到定时器触发，也不该重装/重新请求：
        // 兜底阈值是「间隔 + 180 秒」，300 秒的间隔还不到时候。
        for _ in 0..3 {
            plugin.handle_events(&[Event::Scheduled], &host.invocation());
        }
        assert_eq!(armed(&host), Some(300_000));
        assert_eq!(host.requests().len(), 1, "没变就只数心跳，不该打扰定时器");

        // 再数 4 个心跳（累计 420 秒），仍不到 300 + 180，依旧不该动。
        for _ in 0..4 {
            plugin.handle_events(&[Event::Scheduled], &host.invocation());
        }
        assert_eq!(host.requests().len(), 1, "420 秒 < 300 + 180，还在正常范围内");
        // 第 8 个心跳累计 480 秒 = 300 + 180，这时才认定链断了，兜底重新拉一次。
        plugin.handle_events(&[Event::Scheduled], &host.invocation());
        assert_eq!(host.requests().len(), 2, "累计 480 秒 ≥ 300 + 180，兜底重新拉一次");
    }

    #[test]
    fn a_failed_request_keeps_the_last_price() {
        let host = mock_host(30);
        let mut plugin = start(&host);
        let painted = host.status_items().get(STATUS_ID).cloned().expect("状态栏条目");
        assert!(painted.text.starts_with("BTC 97,120.45"), "{}", painted.text);

        host.on_fetch(|_| Err(Error::Failed("boom".into())));
        plugin.handle_events(&[Event::Timer(TIMER_ID.to_owned())], &host.invocation());

        let failed = host.status_items().get(STATUS_ID).cloned().expect("状态栏条目");
        assert_eq!(failed.text, format!("{} ⚠", painted.text), "失败只加标记，价格留着");
        assert!(failed.tooltip.unwrap_or_default().contains("boom"));
    }

    #[test]
    fn changing_symbols_takes_effect_on_the_next_heartbeat() {
        let host = mock_host(3600);
        let mut plugin = start(&host);
        host.set_setting("symbols", "\"ETHUSDT\"");
        // 接口只返回 BTC，所以这次请求会失败；关键是它确实发了请求并按新设置重装。
        plugin.handle_events(&[Event::Scheduled], &host.invocation());
        assert_eq!(host.requests().len(), 2, "交易对变了要重新请求");
        assert!(host.requests()[1].url.contains("ETHUSDT"));
        assert_eq!(armed(&host), Some(3_600_000));
    }
}
