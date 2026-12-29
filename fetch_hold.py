#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
用 adb uiautomator dump 读取同花顺 App 持仓（对齐 easy-T HoldList / JumpPage）。

写入 etf_hold.json 与 etf_hold/yyyy-mm-dd.json。
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET
from datetime import date, datetime
from pathlib import Path
from typing import Any, Iterable

ROOT = Path(__file__).resolve().parent
BOUNDS_RE = re.compile(r"\[(\d+),(\d+)\]\[(\d+),(\d+)\]")
HEXIN = "com.hexin.plat.android:id"
MAX_SWIPES = 50


def load_dotenv(path: Path) -> None:
    if not path.is_file():
        return
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, _, val = line.partition("=")
        key = key.strip()
        val = val.strip().strip("'").strip('"')
        if key and key not in os.environ:
            os.environ[key] = val


def resolve_adb() -> str:
    candidates = [
        os.environ.get("ADB_PATH", "").strip(),
        os.environ.get("EASY_T_ADB", "").strip(),
    ]
    home = Path.home()
    candidates.extend(
        [
            str(home / "Library/Android/sdk/platform-tools/adb"),
            str(home / "Android/Sdk/platform-tools/adb"),
            shutil.which("adb") or "",
        ]
    )
    for p in candidates:
        if p and Path(p).is_file() and os.access(p, os.X_OK):
            return p
    looked = shutil.which("adb")
    if looked:
        return looked
    return ""


def parse_float(s: str) -> float:
    s = (s or "").replace(",", "").replace(" ", "").strip()
    s = s.removeprefix("仓位").strip().removesuffix("%").strip()
    if not s:
        return 0.0
    try:
        return float(s)
    except ValueError:
        return 0.0


def parse_uint(s: str) -> int:
    s = (s or "").replace(",", "").replace(" ", "").strip()
    if not s:
        return 0
    try:
        return int(float(s))
    except ValueError:
        return 0


class UiNode:
    def __init__(self, el: ET.Element) -> None:
        self.el = el
        self.text = el.get("text") or ""
        self.resource_id = el.get("resource-id") or ""
        self.bounds = el.get("bounds") or ""
        self.children = [UiNode(c) for c in list(el) if c.tag.endswith("node") or c.tag == "node"]

    def get_bounds(self) -> tuple[int, int, int, int]:
        m = BOUNDS_RE.fullmatch(self.bounds.strip())
        if not m:
            raise ValueError(f"invalid bounds: {self.bounds}")
        return tuple(int(x) for x in m.groups())  # type: ignore[return-value]

    def center(self) -> tuple[int, int]:
        x1, y1, x2, y2 = self.get_bounds()
        return x1 + (x2 - x1) // 2, y1 + (y2 - y1) // 2

    def find_by_id(self, resource_id: str) -> UiNode | None:
        if self.resource_id == resource_id:
            return self
        for c in self.children:
            found = c.find_by_id(resource_id)
            if found is not None:
                return found
        return None

    def find_all_by_id(self, resource_id: str) -> list[UiNode]:
        out: list[UiNode] = []
        if self.resource_id == resource_id:
            out.append(self)
        for c in self.children:
            out.extend(c.find_all_by_id(resource_id))
        return out

    def find_all_by_text(self, text: str) -> list[UiNode]:
        out: list[UiNode] = []
        if self.text == text:
            out.append(self)
        for c in self.children:
            out.extend(c.find_all_by_text(text))
        return out

    def child_at(self, index: Iterable[int]) -> UiNode | None:
        temp: UiNode | None = self
        for i in index:
            if temp is None or i < 0 or i >= len(temp.children):
                return None
            temp = temp.children[i]
        return temp


class Adb:
    def __init__(self, binary: str, device: str) -> None:
        self.binary = binary
        self.device = device
        self.data_dir = Path(os.environ.get("ADB_DATA_DIR") or ROOT / ".adb")
        self.data_dir.mkdir(parents=True, exist_ok=True)

    def _prefix(self) -> list[str]:
        cmd = [self.binary]
        if self.device:
            cmd.extend(["-s", self.device])
        return cmd

    def run(self, args: list[str], timeout: int = 60) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            self._prefix() + args,
            check=True,
            capture_output=True,
            text=True,
            timeout=timeout,
        )

    def tap(self, x: int, y: int) -> None:
        self.run(["shell", "input", "tap", str(x), str(y)])

    def swipe(self, x1: int, y1: int, x2: int, y2: int, duration: int = 100) -> None:
        self.run(
            ["shell", "input", "swipe", str(x1), str(y1), str(x2), str(y2), str(duration)]
        )

    def dump_ui(self) -> UiNode:
        remote = "/sdcard/ui.xml"
        with tempfile.NamedTemporaryFile(
            prefix="adb_dump_", suffix=".xml", dir=self.data_dir, delete=False
        ) as tmp:
            local = Path(tmp.name)
        try:
            self.run(["shell", "uiautomator", "dump", remote])
            self.run(["pull", remote, str(local)])
            tree = ET.parse(local)
            root = tree.getroot()
            nodes = [c for c in list(root) if c.tag.endswith("node") or c.tag == "node"]
            if not nodes:
                raise RuntimeError("uiautomator dump 无 node")
            return UiNode(nodes[0])
        finally:
            local.unlink(missing_ok=True)


def find_by_text(root: UiNode, text: str) -> UiNode | None:
    found = root.find_all_by_text(text)
    return found[0] if found else None


def find_by_ids(root: UiNode, *ids: str) -> UiNode | None:
    for rid in ids:
        n = root.find_by_id(rid)
        if n is not None:
            return n
    return None


def click_node(adb: Adb, node: UiNode | None, what: str) -> None:
    if node is None:
        raise RuntimeError(f"未找到节点：{what}")
    x, y = node.center()
    adb.tap(x, y)


def jump_hold(adb: Adb) -> tuple[UiNode, int, int]:
    info = adb.dump_ui()
    x2, y2 = info.get_bounds()[2], info.get_bounds()[3]
    hold = find_by_text(info, "持仓")
    click_node(adb, hold, "持仓")
    info = adb.dump_ui()
    refresh = find_by_ids(
        info,
        f"{HEXIN}/refresh_container",
        f"{HEXIN}/refresh_img_container",
        f"{HEXIN}/refresh_img",
    )
    click_node(adb, refresh, "刷新")
    info = adb.dump_ui()
    return info, x2, y2


def child_text(node: UiNode, *index: int) -> str:
    n = node.child_at(index)
    return n.text if n is not None else ""


def make_hold_row(
    stock_id: str,
    name: str,
    amount: str,
    available_amount: str,
    cost_price: str,
    current_price: str,
) -> dict[str, Any]:
    amt = parse_uint(amount)
    cost = parse_float(cost_price)
    price = parse_float(current_price)
    row: dict[str, Any] = {
        "code": stock_id,
        "name": name,
        "amount": amt,
        "available": parse_uint(available_amount),
        "cost": cost,
        "cost_value": round(amt * cost, 2),
        "price": price,
        "market_value": round(amt * price, 2),
    }
    row["pnl"] = round(row["market_value"] - row["cost_value"], 2)
    if cost > 0:
        row["pnl_pct"] = round((price - cost) / cost * 100, 2)
    else:
        row["pnl_pct"] = None
    return row


def row_completeness(row: dict[str, Any]) -> tuple[int, int, int]:
    """半截列表行常缺现价/可用；用完整度决定是否覆盖已见记录。"""
    price_ok = 1 if float(row.get("price") or 0) > 0 else 0
    avail = int(row.get("available") or 0)
    amt = int(row.get("amount") or 0)
    # 有持仓时可用数量更完整优先；无持仓则不比较 available
    avail_ok = 1 if amt <= 0 or avail > 0 or avail == amt else 0
    return (price_ok, avail_ok, avail)


def is_shanghai(code: str) -> bool:
    return code.startswith(("5", "6", "9"))


def fetch_last_price(code: str) -> float | None:
    """UI 现价缺失时，用东财实时价回补。"""
    market = "1" if is_shanghai(code) else "0"
    q = urllib.parse.urlencode(
        {
            "secid": f"{market}.{code}",
            "fields": "f43,f57,f58,f59,f60",
        }
    )
    url = f"https://push2.eastmoney.com/api/qt/stock/get?{q}"
    req = urllib.request.Request(
        url,
        headers={
            "User-Agent": "Mozilla/5.0",
            "Referer": "https://quote.eastmoney.com/",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=15) as resp:
            payload = json.loads(resp.read().decode("utf-8", errors="replace"))
    except (urllib.error.URLError, TimeoutError, json.JSONDecodeError, OSError):
        return None
    data = payload.get("data") if isinstance(payload, dict) else None
    if not isinstance(data, dict):
        return None
    raw = data.get("f43")
    try:
        scaled = float(raw)
    except (TypeError, ValueError):
        scaled = 0.0
    if scaled <= 0:
        raw = data.get("f60")
        try:
            scaled = float(raw)
        except (TypeError, ValueError):
            return None
    if scaled <= 0:
        return None
    try:
        decimals = int(data.get("f59") or 3)
    except (TypeError, ValueError):
        decimals = 3
    decimals = max(0, min(decimals, 6))
    price = scaled / (10**decimals)
    return round(price, decimals) if price > 0 else None


def load_prev_hold_items() -> dict[str, dict[str, Any]]:
    """优先用上一份历史持仓（按日期），避免读到当天已写坏的 etf_hold.json。"""
    hist_dir = ROOT / "etf_hold"
    today = date.today().isoformat()
    path: Path | None = None
    if hist_dir.is_dir():
        older = sorted(
            p
            for p in hist_dir.glob("????-??-??.json")
            if len(p.stem) == 10 and p.stem < today
        )
        if older:
            path = older[-1]
    if path is None:
        path = ROOT / "etf_hold.json"
    if not path.is_file():
        return {}
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return {}
    items = data.get("items") if isinstance(data, dict) else None
    if not isinstance(items, list):
        return {}
    out: dict[str, dict[str, Any]] = {}
    for item in items:
        if not isinstance(item, dict):
            continue
        code = str(item.get("code") or "").strip()
        if code:
            out[code] = item
    return out


def repair_incomplete_row(item: dict[str, Any], prev: dict[str, Any] | None) -> None:
    """半截行常把可用数量读成 0；在现价也缺失时用昨仓推断。"""
    amt = int(item.get("amount") or 0)
    avail = int(item.get("available") or 0)
    if amt <= 0 or avail > 0 or not prev:
        return
    prev_amt = int(prev.get("amount") or 0)
    prev_avail = int(prev.get("available") or 0)
    if prev_amt <= 0:
        return
    if amt == prev_amt:
        item["available"] = min(prev_avail, amt)
    elif amt > prev_amt:
        # 今日加仓：旧仓可卖，新增部分 T+1
        item["available"] = min(prev_avail, amt)
    else:
        item["available"] = min(amt, prev_avail)


def fill_missing_prices(items: list[dict[str, Any]]) -> list[str]:
    prev_items = load_prev_hold_items()
    fixed: list[str] = []
    for item in items:
        code = str(item.get("code") or "").strip()
        amt = int(item.get("amount") or 0)
        price = float(item.get("price") or 0)
        if not code or amt <= 0 or price > 0:
            continue
        repair_incomplete_row(item, prev_items.get(code))
        quote = fetch_last_price(code)
        if quote is None or quote <= 0:
            continue
        cost = float(item.get("cost") or 0)
        item["price"] = quote
        item["market_value"] = round(amt * quote, 2)
        item["pnl"] = round(item["market_value"] - float(item.get("cost_value") or 0), 2)
        if cost > 0:
            item["pnl_pct"] = round((quote - cost) / cost * 100, 2)
        fixed.append(code)
        time.sleep(0.15)
    return fixed


def hold_list(adb: Adb) -> dict[str, Any]:
    info, screen_x, screen_y = jump_hold(adb)
    position = 0.0
    cangwei = find_by_ids(info, f"{HEXIN}/total_cangwei_text")
    if cangwei is not None:
        s = cangwei.text.removeprefix("仓位 ").removesuffix("%")
        position = parse_float(s)

    cells = info.find_all_by_id(f"{HEXIN}/capital_cell_value")
    total = float_profit = total_value = available = 0.0
    if len(cells) >= 4:
        total = parse_float(cells[0].text)
        float_profit = parse_float(cells[1].text)
        total_value = parse_float(cells[2].text)
        available = parse_float(cells[3].text)

    items: list[dict[str, Any]] = []
    by_code: dict[str, int] = {}
    swipe_count = 0
    ended = False

    while True:
        if find_by_text(info, "持仓管理") is not None:
            ended = True
        rv = find_by_ids(info, f"{HEXIN}/recyclerview_id")
        if rv is None:
            raise RuntimeError("未找到持仓列表 recyclerview_id，请确认同花顺交易页已打开")

        children = rv.children
        n_children = len(children)
        for i, child in enumerate(children):
            # 滑动中首尾常被裁切；已到底（出现「持仓管理」）时末行是完整的
            if swipe_count > 0 and i == 0:
                continue
            if not ended and i + 1 == n_children:
                break
            name = child_text(child, 0, 0, 0, 0, 0, 0)
            stock_id = child_text(child, 0, 0, 1, 0, 0)
            amount = child_text(child, 0, 0, 1, 0, 1, 0)
            available_amount = child_text(child, 0, 0, 1, 0, 1, 1)
            cost_price = child_text(child, 0, 0, 1, 0, 2, 0)
            current_price = child_text(child, 0, 0, 1, 0, 2, 1)
            if not stock_id or not name:
                continue
            row = make_hold_row(
                stock_id, name, amount, available_amount, cost_price, current_price
            )
            prev_idx = by_code.get(stock_id)
            if prev_idx is None:
                by_code[stock_id] = len(items)
                items.append(row)
                continue
            # 半截行可能先被读到（现价/可用为 0），完整行再出现时覆盖
            if row_completeness(row) > row_completeness(items[prev_idx]):
                items[prev_idx] = row

        if ended:
            break
        if swipe_count >= MAX_SWIPES:
            raise RuntimeError(f"滑动超过 {MAX_SWIPES} 次仍未看到「持仓管理」")
        adb.swipe(
            screen_x // 2,
            screen_y // 6 * 4,
            screen_x // 2,
            screen_y // 6 * 3,
            100,
        )
        swipe_count += 1
        info = adb.dump_ui()

    for _ in range(swipe_count + 1):
        adb.swipe(
            screen_x // 2,
            screen_y // 6 * 3,
            screen_x // 2,
            screen_y // 6 * 4,
            100,
        )
        time.sleep(1)

    now = datetime.now()
    return {
        "fetched_at": now.isoformat(timespec="seconds"),
        "date": now.date().isoformat(),
        "position": position,
        "total": total,
        "float_profit": float_profit,
        "total_value": total_value,
        "available": available,
        "items": items,
    }


NAME_OVERRIDES = {
    "515180": "中证红利",
}

TEMP_NAME_RE = re.compile(r"^(XD|XR|DR)")


def load_prev_hold_names() -> dict[str, str]:
    path = ROOT / "etf_hold.json"
    if not path.is_file():
        return {}
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return {}
    items = data.get("items") if isinstance(data, dict) else None
    if not isinstance(items, list):
        return {}
    out: dict[str, str] = {}
    for item in items:
        if not isinstance(item, dict):
            continue
        code = str(item.get("code") or "").strip()
        name = str(item.get("name") or "").strip()
        if code and name and not TEMP_NAME_RE.match(name):
            out[code] = name
    return out


def apply_name_overrides(items: list[dict[str, Any]]) -> None:
    for item in items:
        code = str(item.get("code") or "").strip()
        if code in NAME_OVERRIDES:
            item["name"] = NAME_OVERRIDES[code]


def stabilize_temp_names(items: list[dict[str, Any]]) -> None:
    """券商除权除息日会临时改成 XD/XR/DR 前缀名，沿用上一份规范简称。"""
    prev = load_prev_hold_names()
    for item in items:
        code = str(item.get("code") or "").strip()
        name = str(item.get("name") or "").strip()
        if not code or not TEMP_NAME_RE.match(name):
            continue
        good = NAME_OVERRIDES.get(code) or prev.get(code)
        if good:
            item["name"] = good


def main() -> int:
    load_dotenv(ROOT / ".env")
    adb_bin = resolve_adb()
    if not adb_bin:
        print("未配置 ADB_PATH，请在 .env 中设置 adb 可执行文件路径，例如：", file=sys.stderr)
        print("ADB_PATH=/Users/you/Library/Android/sdk/platform-tools/adb", file=sys.stderr)
        return 1
    device = (
        os.environ.get("ADB_DEVICE", "").strip()
        or os.environ.get("EASY_T_ADB_DEVICE", "").strip()
    )
    adb = Adb(adb_bin, device)
    try:
        snapshot = hold_list(adb)
        stabilize_temp_names(snapshot["items"])
        apply_name_overrides(snapshot["items"])
        filled = fill_missing_prices(snapshot["items"])
    except subprocess.CalledProcessError as e:
        err = (e.stderr or e.stdout or str(e)).strip()
        print(f"adb 失败: {err}", file=sys.stderr)
        return 1
    except Exception as e:
        print(f"error: {e}", file=sys.stderr)
        return 1

    text = json.dumps(snapshot, ensure_ascii=False, indent=2) + "\n"
    latest = ROOT / "etf_hold.json"
    hist_dir = ROOT / "etf_hold"
    hist_dir.mkdir(parents=True, exist_ok=True)
    hist = hist_dir / f"{date.today().isoformat()}.json"
    latest.write_text(text, encoding="utf-8")
    hist.write_text(text, encoding="utf-8")
    write_hold_index(hist_dir)
    print(f"Wrote {latest} ({len(snapshot['items'])} items)")
    print(f"Wrote {hist}")
    if filled:
        print(f"回补现价: {', '.join(filled)}")
    return 0


def write_hold_index(hist_dir: Path) -> None:
    dates = sorted(
        p.stem
        for p in hist_dir.glob("*.json")
        if p.name != "index.json" and len(p.stem) == 10 and p.stem[4:5] == "-"
    )
    hist_dir.joinpath("index.json").write_text(
        json.dumps({"dates": dates}, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )


if __name__ == "__main__":
    raise SystemExit(main())
