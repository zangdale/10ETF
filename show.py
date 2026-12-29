#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""输出最近持仓日的涨幅，格式与日历 ICS 一致。"""

from __future__ import annotations

from build_ics import format_day_report, load_days


def main() -> int:
    days = load_days()
    if not days:
        print("没有持仓历史（etf_hold/yyyy-mm-dd.json）")
        return 1

    day, cur = days[-1]
    prev = days[-2][1] if len(days) >= 2 else None
    _, summary, lines = format_day_report(cur, prev)

    print(day)
    print(summary)
    print()
    print("\n".join(lines))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
