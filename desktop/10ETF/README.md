# 10ETF（Rust / gpui）

菜单栏与页面都在 GPUI 里完成。页面直接读本地 JSON，不启动 HTTP 服务，也不打开 HTML。

## 功能

- 菜单栏今日涨幅、溢价、KDJ、大盘、雪球跳转
- 托盘图标与 Go 版一致
- 窗口页面：
  - 持仓：`etf_hold.json` 汇总与明细
  - 历史：`etf_hold/*.json` 市值 / 总资产曲线
  - K 线：`kline/yyyy/code.json` 收盘曲线与近期日 K
  - 回测：按 info.json 全组合，每月或每周每只 1000 定投
  - 设置：配置 etf_hold 目录与 kline 目录

## 运行

```bash
make tray-rust
```

配置文件：`~/Library/Application Support/10ETF/config.json`。
