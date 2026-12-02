# 10ETF（Rust / gpui）

菜单栏是 GPUI 原生界面。持仓、历史、K 线、回测和设置用系统 WebView 打开程序内的 HTML（`src/html/`），不读取仓库里的网页。设置页写入 `etf_hold` 与 `kline` 路径。持仓页读取 `etf_hold.json`，今日涨跌来自行情轮询。

## 功能

- 菜单栏今日涨幅、溢价、KDJ、大盘、雪球跳转
- 托盘图标与 Go 版一致
- 窗口页面：
  - 持仓 / 历史 / K 线 / 回测 / 设置：WebView 加载程序内的 HTML
- UDS 服务：`~/Library/Application Support/10ETF/http.sock`，只映射上述两个数据目录

## 运行

```bash
make tray-rust
```

配置文件：`~/Library/Application Support/10ETF/config.json`。
