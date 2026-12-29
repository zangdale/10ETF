#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""根据 etf_hold/*.json 生成两份 Mac 日历：上涨（红）与下跌（绿）。"""

from __future__ import annotations

import json
import re
from datetime import date, datetime, timedelta, timezone
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parent
HOLD_DIR = ROOT / "etf_hold"
OUT_UP = ROOT / "calendar-up.ics"
OUT_DOWN = ROOT / "calendar-down.ics"
COLOR_UP = "#FF3B30"
COLOR_DOWN = "#34C759"

NAME_MAP = {
    "100红利": "低波",
    "巴西ETF": "巴西",
    "央企红利": "央企",
    "中证红利": "中证",
    "纳指ETF": "纳指",
    "纳指指数": "纳指",
    "黄金ETF": "黄金",
    "金ETF": "黄金",
    "标普ETF": "标普",
    "豆粕ETF": "豆粕",
    "短融ETF": "短融",
    "国债ETF": "国债",
}

DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")


def load_days() -> list[tuple[str, dict[str, Any]]]:
    rows: list[tuple[str, dict[str, Any]]] = []
    if not HOLD_DIR.is_dir():
        return rows
    for path in sorted(HOLD_DIR.glob("*.json")):
        if path.name == "index.json" or not DATE_RE.match(path.stem):
            continue
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            continue
        if not isinstance(data, dict):
            continue
        day = str(data.get("date") or path.stem).strip()
        if not DATE_RE.match(day):
            day = path.stem
        rows.append((day, data))
    rows.sort(key=lambda x: x[0])
    return rows


def account(data: dict[str, Any]) -> dict[str, float]:
    items = data.get("items") if isinstance(data.get("items"), list) else []
    cost = 0.0
    for it in items:
        if isinstance(it, dict):
            cost += float(it.get("cost_value") or 0)
    pnl = float(data.get("float_profit") or 0)
    return {
        "pnl": pnl,
        "pct": (pnl / cost * 100.0) if cost > 0 else float("nan"),
        "cost": cost,
        "total": float(data.get("total") or 0),
        "mv": float(data.get("total_value") or 0),
    }


def items_by_code(data: dict[str, Any]) -> dict[str, dict[str, Any]]:
    out: dict[str, dict[str, Any]] = {}
    items = data.get("items") if isinstance(data.get("items"), list) else []
    for it in items:
        if not isinstance(it, dict):
            continue
        code = str(it.get("code") or "").strip()
        if not code:
            continue
        out[code] = it
    return out


def fmt_money(v: float | None) -> str:
    if v is None or v != v:  # NaN
        return "—"
    sign = "+" if v > 0 else ""
    return f"{sign}{v:.2f}"


def fmt_pct(v: float | None) -> str:
    if v is None or v != v:
        return "—"
    sign = "+" if v > 0 else ""
    return f"{sign}{v:.2f}%"


def ics_escape(text: str) -> str:
    return (
        text.replace("\\", "\\\\")
        .replace(";", "\\;")
        .replace(",", "\\,")
        .replace("\r\n", "\\n")
        .replace("\n", "\\n")
        .replace("\r", "\\n")
    )


def fold_line(line: str) -> str:
    # RFC 5545: soft-break at 75 octets; continuation lines begin with a space.
    raw = line.encode("utf-8")
    if len(raw) <= 75:
        return line
    parts: list[bytes] = []
    while raw:
        limit = 75 if not parts else 74
        if len(raw) <= limit:
            parts.append(raw)
            break
        cut = limit
        # 避免切断 UTF-8 多字节字符
        while cut > 0 and (raw[cut] & 0xC0) == 0x80:
            cut -= 1
        if cut == 0:
            cut = limit
        parts.append(raw[:cut])
        raw = raw[cut:]
    out = [parts[0].decode("utf-8")]
    for p in parts[1:]:
        out.append(" " + p.decode("utf-8"))
    return "\r\n".join(out)


def ymd_to_date(s: str) -> date:
    y, m, d = (int(x) for x in s.split("-"))
    return date(y, m, d)


def format_day_report(
    cur: dict[str, Any],
    prev: dict[str, Any] | None,
) -> tuple[float, str, list[str]]:
    """返回 (当日盈亏, 标题摘要, 详情行)。格式与日历事件一致。"""
    a = account(cur)
    prev_a = account(prev) if prev else None
    day_pnl = a["pnl"] - prev_a["pnl"] if prev_a else float("nan")
    day_pct = (
        a["pct"] - prev_a["pct"]
        if prev_a and prev_a["pct"] == prev_a["pct"] and a["pct"] == a["pct"]
        else float("nan")
    )

    summary = (
        f"{fmt_money(day_pnl)}({fmt_pct(day_pct)})"
        f"/{fmt_money(a['pnl'])}({fmt_pct(a['pct'])})"
    )

    lines = [
        "【账户】",
        f"今盈 {fmt_money(day_pnl)}({fmt_pct(day_pct)})",
        f"总盈 {fmt_money(a['pnl'])}({fmt_pct(a['pct'])})",
        f"总资产 {fmt_money(a['total'])}",
        f"总市值 {fmt_money(a['mv'])}",
        "",
        "【分 ETF】涨幅/金额（日 | 总）",
    ]

    cur_items = items_by_code(cur)
    prev_items = items_by_code(prev) if prev else {}
    codes = sorted(
        cur_items.keys(),
        key=lambda c: (-float(cur_items[c].get("market_value") or 0), c),
    )
    for code in codes:
        it = cur_items[code]
        name = str(it.get("name") or code).strip() or code
        name = NAME_MAP.get(name, name)
        pnl = float(it.get("pnl") or 0)
        pct = float(it.get("pnl_pct") or 0)
        prev_it = prev_items.get(code)
        if prev_it:
            d_pnl = pnl - float(prev_it.get("pnl") or 0)
            d_pct = pct - float(prev_it.get("pnl_pct") or 0)
        else:
            d_pnl = float("nan")
            d_pct = float("nan")
        lines.append(
            f"{name} {fmt_pct(d_pct)}({fmt_money(d_pnl)})/{fmt_pct(pct)}({fmt_money(pnl)})"
        )
    return day_pnl, summary, lines


def build_event(
    day: str,
    cur: dict[str, Any],
    prev: dict[str, Any] | None,
    now: datetime,
) -> tuple[str, list[str]]:
    day_pnl, summary, body = format_day_report(cur, prev)
    desc = "\n".join(body)
    start = ymd_to_date(day)
    end = start + timedelta(days=1)
    stamp = now.strftime("%Y%m%dT%H%M%SZ")
    side = "up" if day_pnl > 0 else ("down" if day_pnl < 0 else "")
    uid = f"10etf-{side or 'flat'}-{day}@10etf"
    color = COLOR_UP if side == "up" else COLOR_DOWN

    lines_out = [
        "BEGIN:VEVENT",
        f"UID:{uid}",
        f"DTSTAMP:{stamp}",
        f"DTSTART;VALUE=DATE:{start.strftime('%Y%m%d')}",
        f"DTEND;VALUE=DATE:{end.strftime('%Y%m%d')}",
        fold_line(f"SUMMARY:{ics_escape(summary)}"),
        fold_line(f"DESCRIPTION:{ics_escape(desc)}"),
        f"COLOR:{color}",
        "TRANSP:TRANSPARENT",
        "END:VEVENT",
    ]
    return side, lines_out


def build_calendar(name: str, desc: str, color: str, events: list[list[str]]) -> str:
    lines = [
        "BEGIN:VCALENDAR",
        "VERSION:2.0",
        "PRODID:-//10ETF//Hold Daily//CN",
        "CALSCALE:GREGORIAN",
        "METHOD:PUBLISH",
        f"X-WR-CALNAME:{name}",
        f"X-WR-CALDESC:{desc}",
        f"X-APPLE-CALENDAR-COLOR:{color}",
        f"COLOR:{color}",
        "X-WR-TIMEZONE:Asia/Shanghai",
    ]
    for event in events:
        lines.extend(event)
    lines.append("END:VCALENDAR")
    return "\r\n".join(lines) + "\r\n"


def write_ics() -> tuple[Path, Path]:
    days = load_days()
    now = datetime.now(timezone.utc).replace(microsecond=0)
    up: list[list[str]] = []
    down: list[list[str]] = []
    prev_data: dict[str, Any] | None = None
    for day, data in days:
        side, event = build_event(day, data, prev_data, now)
        prev_data = data
        if side == "up":
            up.append(event)
        elif side == "down":
            down.append(event)
    OUT_UP.write_text(
        build_calendar("10ETF 上涨", "账户当日盈利为正的交易日", COLOR_UP, up),
        encoding="utf-8",
        newline="",
    )
    OUT_DOWN.write_text(
        build_calendar("10ETF 下跌", "账户当日盈利为负的交易日", COLOR_DOWN, down),
        encoding="utf-8",
        newline="",
    )
    print(f"Wrote {OUT_UP} ({len(up)} days, red)")
    print(f"Wrote {OUT_DOWN} ({len(down)} days, green)")
    return OUT_UP, OUT_DOWN


def main() -> int:
    write_ics()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
