# Crypto Price

OpenIDEA 插件：把加密货币价格放进右下角状态栏，交易对、刷新间隔、小数位数都能在设置里改。

```
BTC 97,120.45 +1.24% | ETH 3,410.12 -0.86%
```

- 交易对数量不限，写 `BTC` 会自动补成 `BTCUSDT`，也可以直接写 `BTCUSDT`、`ETHBTC`
- 刷新间隔 5–3600 秒，设置页里直接输入秒数
- 小数位数 0–8：0 = 按价格量级自动选（2/4/6/8 位并去掉多余的 0），1–8 = 固定位数
- 可开关 24 小时涨跌幅；状态栏里多个交易对用 `|` 分隔，超过 5 个折叠成 `+N`（悬停看全部）
- 点状态栏条目立即刷新；命令面板里还有 **Crypto Price: 立即刷新报价**、**Crypto Price: 打开设置**
- 请求失败时保留上一次成功的价格，状态栏尾部加 `⚠`，悬停看具体原因

## 安装

- 插件市场里搜 **Crypto Price**，或
- 从 Releases 下载 `.oiplugin`，在 **设置 › 插件** 右上角菜单里安装

需要 OpenIDEA `^1.22`（插件 API 1.22）。

## 权限

只申请一项能力，其余一概没有：

| 能力 | 用途 |
| --- | --- |
| `net:data-api.binance.vision` | 读取公开行情（`GET /api/v3/ticker/24hr`）。唯一的外联请求，不带任何用户信息 |

插件不读项目文件、不执行程序、不写磁盘、不收集数据、不需要 API Key。

## 设置

| 设置 | 默认 | 说明 |
| --- | --- | --- |
| 交易对 | `BTCUSDT, ETHUSDT` | 逗号分隔，数量不限。`BTC` 会自动补成 `BTCUSDT` |
| 刷新间隔（秒） | `30` | 数字输入框，填 5–3600 之间任意整数 |
| 小数位数 | `0` | 0 = 自动；1–8 = 固定位数 |
| 显示 24 小时涨跌幅 | 开 | 关掉后只显示价格 |

## 构建

需要 Rust（edition 2024，即 1.85+）和 `wasm32-wasip2` 目标：

```sh
rustup target add wasm32-wasip2
cargo build --target wasm32-wasip2 --release
mkdir -p dist && cp target/wasm32-wasip2/release/crypto_price.wasm dist/plugin.wasm
cargo test            # 纯逻辑单测，跑在宿主编译目标上
```

有官方 CLI 时可以一步到位（编译 + 拷到 `dist/plugin.wasm` + 校验清单）：

```sh
cargo install --locked --git https://github.com/l0ng-ai/openidea --tag v0.1.59 \
  ide-host --bin openidea-plugin
openidea-plugin build   # 结尾必须是 ok
```

SDK 依赖是 `openidea-plugin = { git = "https://github.com/l0ng-ai/openidea", tag = "v0.1.59" }`。
国内直连 GitHub 慢的话，用镜像做 URL 重写即可，不必改全局 git 配置：

```sh
GIT_CONFIG_COUNT=1 \
GIT_CONFIG_KEY_0="url.https://gh-proxy.com/https://github.com/.insteadOf" \
GIT_CONFIG_VALUE_0="https://github.com/" \
CARGO_NET_GIT_FETCH_WITH_CLI=true \
cargo build --target wasm32-wasip2 --release
```

### 开发模式（改完立刻生效）

把本仓库路径写进 IDE 的 `links.json`（Windows 在 `%APPDATA%\ai.l0ng.openidea\plugins\links.json`）：

```json
{ "paths": ["F:\\code\\plugin\\openidea\\openidea-crypto-price"] }
```

IDE **只在打开「设置 › 插件」时**读这个文件，所以写完要进一次插件页，
列表里才会出现「为开发而链接」的 Crypto Price；之后每次重新构建，重载插件即可看到改动。

## 实现要点

- 定时靠 `host::schedule` 的毫秒级自调度定时器（250 ms–24 h），触发后立刻用同一个 id 重装，
  形成不会断的链：5 秒间隔就是 5000 ms 的定时器。IDE 的 `on-schedule` 最短 60 秒，做不到这个粒度。
- `on-schedule:60` 只当心跳：设置一改（指纹变化）立即按新值拉一次并重装；平时不重装定时器，
  否则 ≥ 60 秒的间隔会被心跳一直往后推、永远等不到触发。心跳还兼作兜底：
  超过「间隔 + 180 秒」没等到定时器，就认为链断了并重新装填。
- `activate` 不直接发请求，只把链尽快接上（250 ms 后触发）。插件空闲 5 分钟会被回收、
  实例状态清零，但定时器保留；若每次激活都拉一次，长间隔就会退化成每次唤醒都拉。
- 请求超时设 4 秒，小于宿主给命令/事件/激活的 5 秒上限；超时按普通失败处理，不会让插件被判崩溃。
- 只有用户主动刷新时才弹通知，定时失败不打扰（间隔 5 秒时否则会刷屏）。

## 发布（维护者）

插件 id 是 `zry.crypto-price`，签名发布者 id 是 `zry`，私钥在 `.publish/zry.key`
（**不进版本库**，泄露等于别人能以你的名义发布）。

```sh
"$CLI" build
"$CLI" pack . --key .publish/zry.key --publisher zry --out dist/zry.crypto-price-0.1.2.oiplugin
"$CLI" check dist/zry.crypto-price-0.1.2.oiplugin        # 按安装时的标准复验，必须 ok
```

签名是对 `openidea-plugin/1\n<id>\n<version>\n<digest>` 的 Ed25519，`digest` 是包内文件
（路径 + 内容，排序）的 BLAKE3。**签完再改任何文件签名即失效**，所以先改完代码和 README 再打包。

社区市场登记见 [`publish/`](publish/)：`publishers/zry.toml` 与 `plugins/zry.crypto-price.toml`
提交到 [l0ng-ai/openidea-plugins](https://github.com/l0ng-ai/openidea-plugins) 的 PR，
`package` 指向本仓库 release 里的 `.oiplugin`，`sha256` 必须与该文件一致。

## 目录

| 路径 | 用途 |
| --- | --- |
| `plugin.toml` | 清单：命令、状态栏条目、设置页、激活事件、能力 |
| `settings.schema.json` | 设置页 schema |
| `src/lib.rs` | 全部逻辑 + 单元测试 |
| `icons/icon.svg` | 插件图标 |
| `dist/plugin.wasm` | 构建产物（IDE 加载的是它，已在 `.gitignore`） |
| `publish/` | 提交社区市场登记仓库用的两个 toml |
