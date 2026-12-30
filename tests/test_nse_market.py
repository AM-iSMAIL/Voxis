"""Offline unit tests for read-only NSE market analysis (Groww + Google News RSS)."""

from __future__ import annotations

import json
from datetime import datetime
from pathlib import Path

import pytest

from voxis import nse_market


def test_normalize_symbol_maps_nifty_and_rejects_injection():
    assert nse_market.normalize_symbol("NIFTY50") == "NIFTY"
    assert nse_market.normalize_symbol("nifty 50") == "NIFTY"
    assert nse_market.normalize_symbol("reliance.ns") == "RELIANCE"
    with pytest.raises(ValueError):
        nse_market.normalize_symbol("RELIANCE/../../etc")


def test_parse_candles_diffs_intraday_volume_per_ist_day_and_handles_null_index_vol():
    # Day 1: 2026-12-23 15:25 IST, Day 2: 2026-12-24 09:15, 09:20, 09:25 IST
    d1 = int(datetime(2026, 12, 23, 15, 25, tzinfo=nse_market.IST).timestamp())
    d2_a = int(datetime(2026, 12, 24, 9, 15, tzinfo=nse_market.IST).timestamp())
    d2_b = int(datetime(2026, 12, 24, 9, 20, tzinfo=nse_market.IST).timestamp())
    d2_c = int(datetime(2026, 12, 24, 9, 25, tzinfo=nse_market.IST).timestamp())

    rows = nse_market._parse_candles(
        {
            "candles": [
                [d1, 100, 101, 99, 100, 50000],
                [d2_a, 100, 102, 100, 101, 1000],
                [d2_b, 101, 103, 101, 102, 3500],
                [d2_c, 102, 102, 101, 101.5, 4000],
            ]
        }
    )
    assert [r["vol"] for r in rows] == [50000.0, 1000.0, 2500.0, 500.0]

    idx_rows = nse_market._parse_candles({"candles": [[d2_a, 25000, 25010, 24990, 25005, None]]}, is_index=True)
    assert idx_rows[0]["vol"] == 0.0


def test_analyze_stock_computes_all_6_signals_and_avoids_stale_nifty_quote():
    base = int(datetime(2026, 12, 24, 10, 0, tzinfo=nse_market.IST).timestamp())
    stock_candles = [
        [base + i * 300, 100 + i * 0.5, 101 + i * 0.5, 99.8 + i * 0.5, 100.4 + i * 0.5, (i + 1) * 1000]
        for i in range(25)
    ]
    nifty_candles = [[base + i * 300, 25000 + i, 25005 + i, 24998 + i, 25002 + i, None] for i in range(25)]
    now_ts = base + 25 * 300 + 60  # 1 min after last candle, during market hours

    def fake_fetch(url: str) -> str:
        if "tr_live_prices" in url and "/NIFTY/" in url:
            raise AssertionError("must not call stale tr_live_prices/NIFTY endpoint")
        if "tr_live_prices" in url:
            return json.dumps({"ltp": 112.5, "dayChangePerc": 1.8, "vwapPrice": 107.0, "lastTradeTime": now_ts - 30})
        if "tr_live_book" in url:
            return json.dumps({"buyBook": {"1": {"qty": 300}}, "sellBook": {"1": {"qty": 100}}})
        if "/chart/" in url and "/NIFTY?" in url:
            return json.dumps({"candles": nifty_candles, "changePerc": 0.4})
        if "/chart/" in url:
            return json.dumps({"candles": stock_candles, "changePerc": 1.8})
        if "news.google.com" in url:
            return "<rss><channel><item><title>RELIANCE order win</title><pubDate>Thu, 24 Dec 2026</pubDate></item></channel></rss>"
        raise AssertionError(url)

    res = nse_market.analyze_stock("RELIANCE", entry=110.0, stop=107.0, qty=10, fetcher=fake_fetch, now_ts=now_ts)
    assert res["ok"] is True
    assert res["stale"] is False and res["market_open"] is True
    assert res["verdict"] == "BULLISH" and res["confidence"] in ("Medium", "High")
    assert res["signals"]["order_book"]["ratio"] == 3.0
    assert res["signals"]["relative_strength_vs_nifty_pct"] == 1.4
    assert res["signals"]["market_context"]["nifty50"] == 25026.0
    assert res["signals"]["news"][0]["title"] == "RELIANCE order win"
    assert res["trade_costs"]["charges_and_slippage"] > 0
    assert res["position_risk_inr"] == 30.0

    # When Groww omits changePerc for NIFTY, compute from previous IST day's close.
    d1 = int(datetime(2026, 12, 23, 15, 25, tzinfo=nse_market.IST).timestamp())
    d2 = int(datetime(2026, 12, 24, 15, 25, tzinfo=nse_market.IST).timestamp())
    chg = nse_market._session_chg_pct(
        {"changePerc": None},
        [
            {"day": "2026-12-23", "open": 25400, "close": 25526.0},
            {"day": "2026-12-24", "open": 25436, "close": 25280.4},
        ],
    )
    assert d1 < d2 and round(chg, 2) == -0.96


def test_estimate_charges_includes_statutory_costs_and_slippage():
    res = nse_market.estimate_charges(1000.0, 1010.0, 10, mode="intraday")
    assert res["gross_pnl"] == 100.0
    assert res["charges_and_slippage"] > 10.0
    assert res["net_pnl"] == round(100.0 - res["charges_and_slippage"], 2)


def test_all_live_tool_enums_are_strings_for_gemini_protobuf():
    from voxis.live.agent import TOOLS

    for spec in TOOLS:
        props = (spec.parameters or {}).get("properties") or {}
        for pname, pdef in props.items():
            if "enum" in pdef:
                assert all(isinstance(v, str) for v in pdef["enum"]), (
                    f"{spec.name}.{pname} has non-string enum: {pdef['enum']}"
                )


def test_monitor_title_detection_alert_diffing_and_watch_bridge(tmp_path, monkeypatch):
    import asyncio
    from types import SimpleNamespace
    from voxis.clock import SessionClock
    from voxis.live.agent import LiveAgent

    status_file = tmp_path / "nse-status.json"
    monkeypatch.setattr(nse_market, "default_status_path", lambda: status_file)

    assert (
        nse_market.detect_symbol_from_titles(["agent.py - Antigravity", "RELIANCE 1228.80 - Groww - Brave"])
        == "RELIANCE"
    )
    assert nse_market.detect_symbol_from_titles(["NIFTY 50 Chart - TradingView"]) == "NIFTY"
    assert nse_market.detect_symbol_from_titles(["README.md - Visual Studio Code"]) is None

    prev = {
        "ok": True,
        "symbol": "TCS",
        "price": 4000.0,
        "verdict": "BULLISH",
        "stale": False,
        "invalidation": 3980.0,
        "signals": {"trend_vwap": {"vwap": 3995.0}, "news": [{"title": "Old headline"}]},
    }
    # Identical tick -> zero alerts (no spam).
    assert nse_market.detect_alert_changes(prev, prev) == []

    cur = {
        "ok": True,
        "symbol": "TCS",
        "price": 3960.0,
        "verdict": "BEARISH",
        "stale": False,
        "invalidation": 4010.0,
        "signals": {"trend_vwap": {"vwap": 3990.0}, "news": [{"title": "TCS Q3 update"}]},
    }
    alerts = nse_market.detect_alert_changes(prev, cur, entry=4000.0, stop=3970.0)
    assert any("ESCAPE" in a for a in alerts)
    assert any("verdict flip" in a for a in alerts)
    assert any("BELOW VWAP" in a for a in alerts)
    assert any("moved down" in a for a in alerts)
    assert any("news:" in a for a in alerts)

    monkeypatch.setattr(nse_market, "analyze_stock", lambda sym, **kw: cur if sym == "TCS" else {"ok": False})
    agent = LiveAgent(SimpleNamespace(clock=SessionClock()), SimpleNamespace(), None, None)

    async def run():
        w = await agent.tool_nse_market(op="watch", symbol="TCS", entry=4000.0, stop=3970.0)
        assert w["ok"] is True and w["watching"] is True
        st = await agent.tool_nse_market(op="status")
        assert "TCS" in st["watchlist"] and "TCS" in st["snapshots"]
        u = await agent.tool_nse_market(op="unwatch", symbol="TCS")
        assert u["ok"] is True and u["watchlist"] == []

    asyncio.run(run())


def test_holding_advice_csv_import_and_position_alerts(tmp_path, monkeypatch):
    import asyncio
    from types import SimpleNamespace
    from voxis.clock import SessionClock
    from voxis.live.agent import LiveAgent

    status_file = tmp_path / "nse-status.json"
    monkeypatch.setattr(nse_market, "default_status_path", lambda: status_file)

    # Intraday HOLD before 15:05 IST
    t_open = datetime(2026, 12, 24, 11, 0, tzinfo=nse_market.IST).timestamp()
    hold = nse_market.compute_holding_advice(
        price=102.0,
        entry=100.0,
        stop=98.0,
        target=106.0,
        mode="intraday",
        bought_at="2026-12-24T09:30",
        score=3,
        vwap=101.0,
        now_s=t_open,
        breakeven_per_share=0.2,
    )
    assert hold["position_action"] == "HOLD"
    assert "15:15 IST" in hold["hold_duration"]
    assert hold["suggested_stop"] == 100.2
    assert hold["elapsed"] == "1h 30m"

    # Intraday square-off window (15:12 IST)
    t_sq = datetime(2026, 12, 24, 15, 12, tzinfo=nse_market.IST).timestamp()
    sq = nse_market.compute_holding_advice(
        price=101.5,
        entry=100.0,
        stop=98.0,
        mode="intraday",
        score=3,
        vwap=101.0,
        now_s=t_sq,
        net_pnl=12.0,
        breakeven_per_share=0.2,
    )
    assert sq["squareoff_soon"] is True
    assert sq["position_action"] == "TAKE PROFIT"
    assert "square-off" in sq["hold_duration"]

    # Delivery HOLD with elapsed days, and never loosening explicit stop
    deliv = nse_market.compute_holding_advice(
        price=525.0,
        entry=500.0,
        stop=515.0,
        mode="delivery",
        bought_at="2026-12-10",
        score=3,
        vwap=522.0,
        ema21=510.0,
        now_s=t_open,
    )
    assert deliv["position_action"] == "HOLD"
    assert deliv["exit_by_ist"] is None
    assert deliv["suggested_stop"] >= 515.0
    assert deliv["elapsed"] and deliv["elapsed"].startswith("14d")

    # Target hit & stop breached (plus stale market caveat)
    tp = nse_market.compute_holding_advice(
        price=110.0, entry=100.0, stop=95.0, target=108.0, mode="intraday", stale=True, now_s=t_open
    )
    assert tp["position_action"] == "TAKE PROFIT" and tp["confidence"] == "High"
    esc = nse_market.compute_holding_advice(
        price=94.0, entry=100.0, stop=95.0, mode="intraday", stale=True, now_s=t_open
    )
    assert esc["position_action"] == "ESCAPE" and esc["suggested_stop"] == 95.0
    st_hold = nse_market.compute_holding_advice(
        price=101.0, entry=100.0, score=3, vwap=100.5, mode="delivery", stale=True, market_open=False, now_s=t_open
    )
    assert st_hold["confidence"] == "Low" and st_hold["hold_duration"].startswith("Market closed")

    # CSV import supports Zerodha/Groww aliases, skips bad/zero rows, preserves existing stop/target
    csv_path = tmp_path / "holdings.csv"
    csv_path.write_text(
        "Trading Symbol,Quantity,Average Price,Product,Buy Date\n"
        "RELIANCE.NS,10,1200.50,CNC,2026-12-15\n"
        "TCS,0,4000,MIS,\n"
        "BAD/SYM,5,100,CNC,\n"
        "NAVA,20,510,MIS,2026-12-24\n",
        encoding="utf-8",
    )
    res1 = nse_market.import_holdings_csv(csv_path, status_path=status_file)
    assert res1["ok"] is True and res1["imported"] == ["RELIANCE", "NAVA"] and len(res1["skipped"]) == 2
    st = nse_market.load_status(status_file)
    st["watchlist"]["NAVA"]["stop"] = 500.0
    st["watchlist"]["NAVA"]["target"] = 540.0
    nse_market.save_status(st, status_file)
    nse_market.import_holdings_csv(csv_path, status_path=status_file)
    st2 = nse_market.load_status(status_file)
    assert st2["watchlist"]["NAVA"]["stop"] == 500.0 and st2["watchlist"]["NAVA"]["target"] == 540.0
    assert st2["watchlist"]["RELIANCE"]["mode"] == "delivery" and st2["watchlist"]["NAVA"]["mode"] == "intraday"

    # Target hit + action flip + square-off alerts
    prev_p = {
        "ok": True,
        "symbol": "NAVA",
        "price": 520.0,
        "verdict": "BULLISH",
        "stale": False,
        "holding_advice": {"position_action": "HOLD", "squareoff_soon": False},
    }
    cur_p = {
        "ok": True,
        "symbol": "NAVA",
        "price": 541.0,
        "verdict": "BULLISH",
        "stale": False,
        "holding_advice": {
            "position_action": "TAKE PROFIT",
            "squareoff_soon": True,
            "suggested_stop": 538.3,
            "hold_duration": "Exit now",
        },
    }
    alerts = nse_market.detect_alert_changes(prev_p, cur_p, entry=510.0, stop=500.0, target=540.0)
    assert any("TARGET HIT" in a for a in alerts)
    assert any("square-off warning" in a for a in alerts)
    assert any("action flip: HOLD -> TAKE PROFIT" in a for a in alerts)

    # LiveAgent op="positions"
    monkeypatch.setattr(nse_market, "analyze_stock", lambda sym, **kw: {**cur_p, "symbol": sym})
    agent = LiveAgent(SimpleNamespace(clock=SessionClock()), SimpleNamespace(), None, None)

    async def run():
        w = await agent.tool_nse_market(
            op="watch", symbol="NAVA", entry=510.0, stop=500.0, target=540.0, qty=20, bought_at="2026-12-24"
        )
        assert w["ok"] is True and w["watching"] is True
        pos = await agent.tool_nse_market(op="positions")
        assert pos["ok"] is True and pos["count"] == 2
        assert {p["symbol"] for p in pos["positions"]} == {"RELIANCE", "NAVA"}

    asyncio.run(run())


def test_market_scanner_ranks_liquid_movers_and_alerts_only_on_changes(tmp_path, monkeypatch):
    import asyncio
    from types import SimpleNamespace
    from voxis.clock import SessionClock
    from voxis.live.agent import LiveAgent

    status_file = tmp_path / "nse-status.json"
    monkeypatch.setattr(nse_market, "default_status_path", lambda: status_file)
    now_ts = datetime(2026, 12, 24, 11, 0, tzinfo=nse_market.IST).timestamp()

    def make_rec(sym, ltp, chg, vol, yhigh=1000.0, high=None):
        return {
            "nseScriptCode": sym,
            "companyShortName": sym,
            "yearlyHighPrice": yhigh,
            "livePriceDto": {
                "ltp": ltp,
                "high": high or ltp,
                "dayChangePerc": chg,
                "volume": vol,
                "tsInMillis": now_ts - 30,
            },
        }

    call_n = {"n": 0}

    def fake_post(url, body):
        assert "all_stocks" in url
        call_n["n"] += 1
        recs = [
            make_rec("ALPHA", 500.0, 2.0 if call_n["n"] == 1 else 4.2, 200_000, yhigh=505.0),
            make_rec("BETA", 200.0, -3.5, 150_000, yhigh=300.0),
            make_rec("ILLIQ", 50.0, 19.0, 1_000, yhigh=60.0),
        ]
        if call_n["n"] >= 2:
            recs.append(make_rec("GAMMA", 100.0, 5.1, 300_000, yhigh=101.0))
        return json.dumps({"totalRecords": 5220, "records": recs})

    s1 = nse_market.scan_market(limit=2, min_volume=50_000, poster=fake_post, now_ts=now_ts)
    assert s1["ok"] is True and s1["stale"] is False and s1["total_universe"] == 5220
    assert s1["scanned"] == 3 and s1["liquid"] == 2
    assert s1["top_gainers"][0]["symbol"] == "ALPHA"
    assert s1["top_losers"][0]["symbol"] == "BETA"
    assert s1["breakouts"][0]["symbol"] == "ALPHA"
    assert nse_market.record_market_scan(s1, path=status_file) == []

    s2 = nse_market.scan_market(limit=2, min_volume=50_000, poster=fake_post, now_ts=now_ts)
    alerts = nse_market.record_market_scan(s2, path=status_file)
    assert any("GAMMA" in a and "SCAN mover" in a for a in alerts)
    assert any("ALPHA" in a and "SCAN surge" in a for a in alerts)

    monkeypatch.setattr(nse_market, "scan_market", lambda **kw: s2)
    agent = LiveAgent(SimpleNamespace(clock=SessionClock()), SimpleNamespace(), None, None)
    res = asyncio.run(agent.tool_nse_market(op="scan"))
    assert res["ok"] is True and res["top_gainers"][0]["symbol"] == "GAMMA"


def test_trading_platforms_open_in_native_windows_browser():
    from types import SimpleNamespace
    from voxis.clock import SessionClock
    from voxis.live.agent import LiveAgent, build_live_prompt

    agent = LiveAgent(SimpleNamespace(clock=SessionClock()), SimpleNamespace(), None, None)
    assert agent._fix_open_target('open "Groww"') == 'open "https://groww.in/stocks"'
    assert agent._fix_open_target('open "Kite"') == 'open "https://kite.zerodha.com"'
    assert agent._fix_open_target('open "Zerodha Kite"') == 'open "https://kite.zerodha.com"'
    assert agent._fix_open_target('open "TradingView"') == 'open "https://in.tradingview.com"'
    assert agent._fix_open_target('open "Upstox"') == 'open "https://pro.upstox.com"'
    assert agent._fix_open_target('open "Angel One"') == 'open "https://www.angelone.in"'
    agent.user_text = "open my trading platform in the browser"
    assert agent._fix_open_target('open "browser"') == 'open "Brave"'
    agent.user_text = "open BrowserOS Neo"
    assert agent._fix_open_target('open "BrowserOS Neo"') == 'open "BrowserOS neo"'
    agent.user_text = "open browser os neo"
    assert agent._fix_open_target('open "browser"') == 'open "BrowserOS neo"'
    assert agent._fix_open_target('open "browser os neo"') == 'open "BrowserOS neo"'
    assert agent._fix_open_target('open "BrowserOS"') == 'open "BrowserOS neo"'
    assert agent._fix_open_target('open "os neo"') == 'open "BrowserOS neo"'
    assert agent._fix_open_target('open "iOS browser"') == 'open "BrowserOS neo"'
    agent.user_text = "open chromium"
    assert agent._fix_open_target('open "chromium"') == 'open "chromium"'
    agent.user_text = "open Brave"
    assert agent._fix_open_target('open "BrowserOS neo"') == 'open "BrowserOS neo"'
    prompt = build_live_prompt("windows")
    assert "inside BrowserOS neo" in prompt and "Never open a URL in Brave if the user asked for OS neo" in prompt
    assert "virtual machine" not in prompt.lower()
    assert "chromium" not in prompt.lower()
    assert "NEVER open any app just because" in prompt
    assert "BrowserOS neo" in prompt and "https://groww.in/stocks" in prompt


def test_close_all_app_windows_and_say_action_guard():
    import asyncio
    from types import SimpleNamespace
    from voxis import win_close
    from voxis.clock import SessionClock
    from voxis.live.agent import LiveAgent

    assert win_close.extract_close_target("close all the brave windows") == "brave"
    assert win_close.extract_close_target("close brave windows") == "brave"
    assert win_close.extract_close_target("close all brave windows") == "brave"
    assert win_close.extract_close_target("close every chrome window") == "chrome"
    assert win_close.extract_close_target("close all the browser os neo windows") == "browser os neo"
    assert win_close.extract_close_target("close all windows") == "__all__"
    assert win_close.extract_close_target("close this window") is None
    assert win_close.extract_close_target("close brave tab") is None
    assert win_close.extract_close_target("close all tabs") is None

    emitted: list[tuple[str, dict]] = []

    class FakeSession:
        clock = SessionClock()

        async def emit(self, kind, **kw):
            emitted.append((kind, kw))

    agent = LiveAgent(FakeSession(), SimpleNamespace(), None, None)

    async def run():
        r1 = await agent.tool_say("Opening BrowserOSneo.")
        assert r1["ok"] is False and emitted == []
        r2 = await agent.tool_say("https://groww.in/stocks")
        assert r2["ok"] is True and len(emitted) == 1

    asyncio.run(run())


def test_verify_state_labels_browseros_neo_window(monkeypatch):
    import asyncio
    from types import SimpleNamespace
    from voxis import win_close
    from voxis.clock import SessionClock
    from voxis.live.agent import LiveAgent

    fake_wins = [
        SimpleNamespace(exe_stem="chrome", title="Invest in Stocks - Groww - BrowserOS neo"),
        SimpleNamespace(exe_stem="brave", title="Invest in Stocks - Groww - Brave"),
    ]
    monkeypatch.setattr(win_close, "list_open_windows", lambda: fake_wins)
    agent = LiveAgent(SimpleNamespace(clock=SessionClock(), state={}), SimpleNamespace(), None, None)
    st = asyncio.run(agent.tool_verify_state())
    assert st["open_windows"][0]["app"] == "BrowserOS neo"
    assert st["open_windows"][1]["app"] == "brave"


def test_http_cache_and_status_mtime_cache(tmp_path, monkeypatch):
    nse_market.clear_cache()
    calls = {"n": 0}

    def fake_get(url):
        calls["n"] += 1
        return '{"ok": 1}'

    monkeypatch.setattr(nse_market, "_http_get", fake_get)
    assert nse_market._http_get_cached("https://example.com/q", 10.0) == '{"ok": 1}'
    assert nse_market._http_get_cached("https://example.com/q", 10.0) == '{"ok": 1}'
    assert calls["n"] == 1

    p = tmp_path / "nse-status.json"
    nse_market.save_status({"version": 1, "watchlist": {"NAVA": {}}, "snapshots": {}, "alerts": []}, p)
    s1 = nse_market.load_status(p)
    s1["watchlist"]["MUTATE"] = {}
    s2 = nse_market.load_status(p)
    assert "NAVA" in s2["watchlist"] and "MUTATE" not in s2["watchlist"]


def test_review_fixes_transitions_locking_stale_csv_titles_and_browseros(tmp_path, monkeypatch):
    import asyncio
    from concurrent.futures import ThreadPoolExecutor
    from types import SimpleNamespace
    from voxis import win_close
    from voxis.clock import SessionClock
    from voxis.live.agent import LiveAgent

    status_file = tmp_path / "nse-status.json"
    monkeypatch.setattr(nse_market, "default_status_path", lambda: status_file)

    # 1. ESCAPE / TARGET HIT emit only on transition (no repeat spam)
    prev_stop = {"ok": True, "symbol": "TCS", "price": 94.0, "verdict": "BEARISH", "stale": True}
    cur_stop = {"ok": True, "symbol": "TCS", "price": 93.8, "verdict": "BEARISH", "stale": True}
    assert nse_market.detect_alert_changes(None, prev_stop, entry=100.0, stop=95.0) == [
        "TCS ESCAPE: price 94.0 breached stop 95.0"
    ]
    assert nse_market.detect_alert_changes(prev_stop, cur_stop, entry=100.0, stop=95.0) == []
    prev_tp = {"ok": True, "symbol": "TCS", "price": 111.0, "verdict": "BULLISH", "stale": True}
    cur_tp = {"ok": True, "symbol": "TCS", "price": 111.2, "verdict": "BULLISH", "stale": True}
    assert nse_market.detect_alert_changes(None, prev_tp, entry=100.0, target=110.0) == [
        "TCS TARGET HIT: price 111.0 reached 110.0"
    ]
    assert nse_market.detect_alert_changes(prev_tp, cur_tp, entry=100.0, target=110.0) == []

    # 2. Serialized update_status prevents lost updates across concurrent threads
    nse_market.save_status(nse_market._empty_status(), status_file)
    with ThreadPoolExecutor(max_workers=4) as ex:
        list(
            ex.map(
                lambda i: nse_market.update_status(lambda st: st["watchlist"].setdefault(f"S{i}", {}), status_file),
                range(12),
            )
        )
    assert len(nse_market.load_status(status_file)["watchlist"]) == 12

    # 3. op="watch" without entry/stop preserves imported holding metadata
    monkeypatch.setattr(
        nse_market,
        "analyze_stock",
        lambda sym, **kw: {"ok": True, "symbol": sym, "price": 520.0, "verdict": "NEUTRAL", "stale": True},
    )
    agent = LiveAgent(SimpleNamespace(clock=SessionClock()), SimpleNamespace(), None, None)

    async def run():
        await agent.tool_nse_market(
            op="watch", symbol="NAVA", entry=510.0, stop=500.0, target=540.0, qty=20, mode="delivery"
        )
        await agent.tool_nse_market(op="watch", symbol="NAVA")
        pos = await agent.tool_nse_market(op="positions")
        m = pos["positions"][0]["position"]
        assert (
            m["entry"] == 510.0
            and m["stop"] == 500.0
            and m["target"] == 540.0
            and m["qty"] == 20
            and m["mode"] == "delivery"
        )

    asyncio.run(run())

    # 4. Missing timestamps are marked stale even during weekday market hours
    weekday_ts = datetime(2026, 12, 24, 11, 0, tzinfo=nse_market.IST).timestamp()
    scan_no_ts = nse_market.scan_market(
        poster=lambda u, b: json.dumps(
            {
                "totalRecords": 1,
                "records": [{"nseScriptCode": "ALPHA", "livePriceDto": {"ltp": 100.0, "volume": 100000}}],
            }
        ),
        now_ts=weekday_ts,
    )
    assert scan_no_ts["ok"] is True and scan_no_ts["stale"] is True

    # 5. Fractional CSV qty rounding to 0 is skipped
    rows, skipped = nse_market.parse_holdings_csv("Symbol,Qty,Avg Price\nTCS,0.5,4000\n")
    assert rows == [] and len(skipped) == 1

    # 6. Tab noise words rejected while NSE:-prefixed and real tickers still match
    assert nse_market.detect_symbol_from_titles(["IPO GMP Live - Groww - Brave"]) is None
    assert nse_market.detect_symbol_from_titles(["US Market News - Yahoo Finance"]) is None
    assert nse_market.detect_symbol_from_titles(["NSE:TC - TradingView"]) == "TC"

    # 7. close_app("BrowserOS neo") matches only BrowserOS neo windows
    wins = [
        win_close.TopWindow(
            hwnd=1, pid=2, exe_stem="chrome", class_name="Chrome_WidgetWin_1", title="Groww - BrowserOS neo"
        ),
        win_close.TopWindow(
            hwnd=3, pid=4, exe_stem="chrome", class_name="Chrome_WidgetWin_1", title="New Tab - Google Chrome"
        ),
    ]
    matched = win_close.select_windows_to_close("BrowserOS neo", wins)
    assert [w.hwnd for w in matched] == [1]

    # 8. Partial watch preserves delivery interval/mode; analyze reuses saved position meta
    monkeypatch.setattr(
        nse_market,
        "analyze_stock",
        lambda sym, **kw: {
            "ok": True,
            "symbol": sym,
            "price": 500.0,
            "verdict": "NEUTRAL",
            "stale": False,
            "stop": kw.get("stop"),
            "entry": kw.get("entry"),
            **(
                {"holding_advice": {"position_action": "HOLD", "hold_duration": "Hold swing"}}
                if kw.get("entry")
                else {}
            ),
        },
    )

    async def run_preserve():
        await agent.tool_nse_market(op="watch", symbol="TCS", entry=4000.0, qty=5, mode="delivery", interval=1440)
        await agent.tool_nse_market(op="watch", symbol="TCS", stop=3900.0)
        await agent.tool_nse_market(op="watch", symbol="TCS", entry=4010.0)
        m = nse_market.load_status(status_file)["watchlist"]["TCS"]
        assert m["interval"] == 1440 and m["mode"] == "delivery" and m["stop"] == 3900.0 and m["entry"] == 4010.0
        await agent.tool_nse_market(op="analyze", symbol="TCS")
        assert "holding_advice" in nse_market.load_status(status_file)["snapshots"]["TCS"]

    asyncio.run(run_preserve())

    # 9. Raising stop past current price emits ESCAPE once, then silences on repeat tick
    p_low = {"ok": True, "symbol": "TCS", "price": 500.0, "stop": 490.0, "verdict": "NEUTRAL", "stale": False}
    p_raised = {"ok": True, "symbol": "TCS", "price": 500.0, "stop": 505.0, "verdict": "NEUTRAL", "stale": False}
    assert nse_market.detect_alert_changes(p_low, p_raised, entry=480.0, stop=505.0, mode="delivery") == [
        "TCS ESCAPE: price 500.0 breached stop 505.0"
    ]
    assert nse_market.detect_alert_changes(p_raised, p_raised, entry=480.0, stop=505.0, mode="delivery") == []

    # 10. No-op update_status skips save_status
    saves = {"n": 0}
    orig_save = nse_market.save_status
    monkeypatch.setattr(
        nse_market, "save_status", lambda s, p=None: (saves.__setitem__("n", saves["n"] + 1), orig_save(s, p))
    )
    nse_market.remove_watchlist_entry("NOPE", path=status_file)
    assert saves["n"] == 0


def test_news_flip_flop_and_stale_news_suppressed(tmp_path: Path):
    status_path = tmp_path / "nse-status.json"
    snap_a = {
        "ok": True,
        "symbol": "ENCUBE",
        "price": 1100.0,
        "verdict": "NEUTRAL",
        "stale": False,
        "signals": {"trend_vwap": {"vwap": 1100.0}, "news": [{"title": "Headline A - Yahoo"}]},
    }
    snap_b = {**snap_a, "signals": {"trend_vwap": {"vwap": 1100.0}, "news": [{"title": "Headline B - Value Research"}]}}
    snap_a_stale = {
        **snap_a,
        "stale": True,
        "signals": {"trend_vwap": {"vwap": 1100.0}, "news": [{"title": "Brand New Stale"}]},
    }

    assert any("live watch started" in a for a in nse_market.record_snapshot("ENCUBE", snap_a, path=status_path))
    assert nse_market.record_snapshot("ENCUBE", snap_b, path=status_path) == [
        "ENCUBE news: Headline B - Value Research"
    ]
    # RSS reordering back to Headline A must never re-alert.
    assert nse_market.record_snapshot("ENCUBE", snap_a, path=status_path) == []
    # Stale (closed-market) snapshots suppress passive news alerts.
    assert nse_market.record_snapshot("ENCUBE", snap_a_stale, path=status_path) == []


def test_frozen_flat_stock_never_bullish_and_excluded_from_scan():
    import json
    from datetime import datetime

    # 10:00 AM IST on Tuesday 2026-12-29
    now_s = datetime(2026, 12, 29, 10, 0, tzinfo=nse_market.IST).timestamp()
    t0 = int(now_s) - 1800
    # Stock gapped up +2.2% vs NIFTY 0%, then froze flat on 1 share/bar
    candles = [[t0 + i * 300, 1422.0, 1422.0, 1422.0, 1422.0, 1000 + i] for i in range(6)]
    candles[0] = [t0, 1390.0, 1422.0, 1390.0, 1422.0, 995]
    n_candles = [[t0 + i * 300, 25000.0, 25010.0, 24990.0, 25000.0, None] for i in range(6)]

    def fake_fetch(url: str) -> str:
        if "tr_live_prices" in url:
            return json.dumps(
                {"ltp": 1422.0, "dayChangePerc": 2.21, "vwapPrice": 1410.0, "lastTradeTime": int(now_s) - 30}
            )
        if "tr_live_book" in url:
            return json.dumps(
                {"buyBook": {"1": {"price": 1362, "qty": 16}}, "sellBook": {"1": {"price": 1430, "qty": 8}}}
            )
        if "/NIFTY?" in url:
            return json.dumps({"candles": n_candles})
        if "charting_service" in url:
            return json.dumps({"candles": candles})
        return "<rss><channel></channel></rss>"

    res = nse_market.analyze_stock("NINSYS", fetcher=fake_fetch, now_ts=now_s)
    assert res["ok"] is True
    assert res["frozen"] is True
    assert res["verdict"] == "NEUTRAL"
    assert res["confidence"] == "Low"
    # Flat open==close candles must not count as green buying volume
    assert res["signals"]["volume_pressure"]["green_vol"] == 995

    def fake_post(url: str, body: dict) -> str:
        return json.dumps(
            {
                "totalRecords": 2,
                "records": [
                    {
                        "nseScriptCode": "FROZEN",
                        "companyShortName": "Frozen Co",
                        "livePriceDto": {
                            "ltp": 1422.0,
                            "high": 1422.0,
                            "low": 1422.0,
                            "dayChangePerc": 2.21,
                            "volume": 100000,
                            "tsInMillis": int(now_s * 1000),
                        },
                    },
                    {
                        "nseScriptCode": "ACTIVE",
                        "companyShortName": "Active Co",
                        "livePriceDto": {
                            "ltp": 520.0,
                            "high": 522.0,
                            "low": 500.0,
                            "dayChangePerc": 4.0,
                            "volume": 200000,
                            "tsInMillis": int(now_s * 1000),
                        },
                    },
                ],
            }
        )

    scan = nse_market.scan_market(poster=fake_post, now_ts=now_s)
    assert scan["ok"] is True
    syms = [r["symbol"] for r in scan["top_gainers"]]
    assert "ACTIVE" in syms and "FROZEN" not in syms


def test_task_add_does_not_start_stuck_active_task_timer():
    import asyncio
    from types import SimpleNamespace
    from voxis.clock import SessionClock
    from voxis.live.agent import LiveAgent

    class FakeTasks:
        def __init__(self):
            self.added = []

        def add(self, text):
            self.added.append(text)
            raise AssertionError("s.tasks.add must not create a forever-active timer")

    s = SimpleNamespace(clock=SessionClock(), tasks=FakeTasks(), memory_enabled=True)
    agent = LiveAgent(s, SimpleNamespace(), None, None)
    res = asyncio.run(agent.tool_task(op="add", text="Open BrowserOS neo at 12:32"))
    assert res["ok"] is True and res["saved_as"] == "todo"
    assert s.tasks.added == []
    assert any("12:32" in t["text"] for t in agent.memory.load()["todos"])


def test_session_stop_clears_orphaned_active_task():
    import asyncio
    from voxis.config import Config
    from voxis.server.session import Session

    s = Session(Config())
    t = s.tasks.add("Orphaned stuck task")
    assert s.tasks.active() is not None and s.tasks.active().id == t.id and s.current is None
    asyncio.run(s.stop(notify=False))
    assert s.tasks.active() is None


def test_open_groww_in_os_neo_targets_browseros_neo_not_brave(monkeypatch):
    import asyncio
    from contextlib import contextmanager
    from types import SimpleNamespace
    from voxis.clock import SessionClock
    from voxis.live import agent as agent_mod

    launched: list[str] = []
    monkeypatch.setattr(
        agent_mod,
        "_launch_url_in_neo",
        lambda url: (launched.append(url), {"ok": True, "url": url, "browser": "BrowserOS neo"})[1],
    )
    assert agent_mod._OPEN_IN_NEO_RE.match("open grow in os neo") is not None
    assert (
        agent_mod._resolve_site_url(agent_mod._OPEN_IN_NEO_RE.match("open grow in os neo").group(1))
        == "https://groww.in/stocks"
    )
    assert agent_mod._resolve_site_url("grow") == "https://groww.in/stocks"
    assert agent_mod._resolve_site_url("groww.in") == "https://groww.in"
    assert agent_mod._resolve_site_url('https://evil.com/"--flag') is None
    assert agent_mod._resolve_site_url("https://user:pass@groww.in") is None

    class FakeSession:
        clock = SessionClock()
        mode = "drive"
        ring = SimpleNamespace(seq=0, newest=lambda: None)

        @contextmanager
        def live_turn(self):
            yield True

        async def live_act(self, lines):
            raise AssertionError(f"must not launch default Brave via live_act: {lines}")

    ag = agent_mod.LiveAgent(FakeSession(), SimpleNamespace(), None, None)

    async def run():
        ag.user_text = "open grow in os neo"
        r1 = await ag.tool_act(['open "https://groww.in/stocks"'])
        assert r1["ok"] is True and launched == ["https://groww.in/stocks"]
        # Duplicate in same turn is skipped cleanly
        r2 = await ag.tool_act(['open "Groww"'])
        assert r2["ok"] is True and launched == ["https://groww.in/stocks"]
        # Inline "in OS neo" form works even without user_text
        ag.user_text = ""
        ag._last_opens.clear()
        r3 = await ag.tool_act(['open "Kite in OS neo"'])
        assert r3["ok"] is True and launched[-1] == "https://kite.zerodha.com"

    asyncio.run(run())
