"""Zero-auth, read-only NSE market data & 6-signal analysis (Groww web + Google News RSS).

Strictly read-only: never places orders, never stores credentials, and never
hardcodes capital, leverage, or a stock watchlist. Uses httpx keep-alive when
available with stdlib urllib fallback.
"""

from __future__ import annotations

import atexit
import copy
import csv
import io
import os
import json
import re
import tempfile
import threading
import time
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any, Callable

try:
    import httpx
except Exception:  # pragma: no cover - stdlib fallback if httpx absent
    httpx = None  # type: ignore[assignment]

IST = timezone(timedelta(hours=5, minutes=30))
_UA = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/131.0.0.0 Safari/537.36"
_TIMEOUT_S = 8.0
_SYM_RE = re.compile(r"^[A-Z0-9&-]{1,24}$")
_VALID_INTERVALS = (5, 60, 1440)
_NIFTY_ALIASES = {"NIFTY", "NIFTY50", "NIFTY 50", "^NSEI", "NSEI"}

FetchText = Callable[[str], str]


def normalize_symbol(symbol: str) -> str:
    raw = " ".join((symbol or "").strip().upper().split())
    if raw in _NIFTY_ALIASES:
        return "NIFTY"
    raw = raw.removesuffix(".NS").removesuffix(".NSE")
    if not _SYM_RE.match(raw):
        raise ValueError(f"invalid NSE symbol {symbol!r}")
    return raw


_CLIENT_LOCK = threading.Lock()
_HTTP_CLIENT: Any = None
_EXECUTOR = ThreadPoolExecutor(max_workers=8, thread_name_prefix="voxis-nse")


def _shutdown_resources() -> None:
    global _HTTP_CLIENT
    with _CLIENT_LOCK:
        client, _HTTP_CLIENT = _HTTP_CLIENT, None
    if client is not None:
        try:
            client.close()
        except Exception:
            pass
    _EXECUTOR.shutdown(wait=False)


atexit.register(_shutdown_resources)
_CACHE_LOCK = threading.Lock()
_HTTP_CACHE: dict[str, tuple[float, str]] = {}
_MAX_CACHE_ENTRIES = 128
_STATUS_CACHE_LOCK = threading.Lock()
_STATUS_IO_LOCK = threading.Lock()
_STATUS_CACHE: dict[Path, tuple[tuple[int, int], dict[str, Any]]] = {}

_QUOTE_TTL_S = 2.0
_CANDLE_TTL_S = 15.0
_NEWS_TTL_S = 300.0
_SCAN_TTL_S = 15.0


def _get_http_client() -> Any:
    global _HTTP_CLIENT
    if httpx is None:
        return None
    if _HTTP_CLIENT is None:
        with _CLIENT_LOCK:
            if _HTTP_CLIENT is None:
                _HTTP_CLIENT = httpx.Client(
                    timeout=httpx.Timeout(_TIMEOUT_S, connect=3.5),
                    limits=httpx.Limits(max_connections=16, max_keepalive_connections=8, keepalive_expiry=45.0),
                    headers={"User-Agent": _UA, "Accept": "application/json, application/xml, text/xml"},
                    follow_redirects=False,
                )
    return _HTTP_CLIENT


def _cache_get(key: str) -> str | None:
    now = time.monotonic()
    with _CACHE_LOCK:
        hit = _HTTP_CACHE.get(key)
        if hit is not None and hit[0] > now:
            return hit[1]
        if hit is not None:
            _HTTP_CACHE.pop(key, None)
    return None


def _cache_set(key: str, val: str, ttl_s: float) -> None:
    if ttl_s <= 0:
        return
    exp = time.monotonic() + ttl_s
    with _CACHE_LOCK:
        if len(_HTTP_CACHE) >= _MAX_CACHE_ENTRIES:
            now = time.monotonic()
            for k in [k for k, (e, _) in _HTTP_CACHE.items() if e <= now]:
                _HTTP_CACHE.pop(k, None)
            if len(_HTTP_CACHE) >= _MAX_CACHE_ENTRIES:
                _HTTP_CACHE.pop(next(iter(_HTTP_CACHE)), None)
        _HTTP_CACHE[key] = (exp, val)


def clear_cache() -> None:
    with _CACHE_LOCK:
        _HTTP_CACHE.clear()
    with _STATUS_CACHE_LOCK:
        _STATUS_CACHE.clear()


def _http_get(url: str) -> str:
    client = _get_http_client()
    if client is not None:
        resp = client.get(url)
        resp.raise_for_status()
        return resp.text
    req = urllib.request.Request(
        url, headers={"User-Agent": _UA, "Accept": "application/json, application/xml, text/xml"}
    )
    with urllib.request.urlopen(req, timeout=_TIMEOUT_S) as resp:
        return resp.read().decode("utf-8", "replace")


def _http_get_cached(url: str, ttl_s: float, *, cache_key: str | None = None) -> str:
    key = cache_key or f"GET:{url}"
    hit = _cache_get(key)
    if hit is not None:
        return hit
    val = _http_get(url)
    _cache_set(key, val, ttl_s)
    return val


def _http_post_json(url: str, payload: dict[str, Any]) -> str:
    client = _get_http_client()
    if client is not None:
        resp = client.post(url, json=payload, headers={"Content-Type": "application/json"})
        resp.raise_for_status()
        return resp.text
    data = json.dumps(payload).encode("utf-8")
    req = urllib.request.Request(
        url,
        data=data,
        method="POST",
        headers={"User-Agent": _UA, "Accept": "application/json", "Content-Type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=_TIMEOUT_S) as resp:
        return resp.read().decode("utf-8", "replace")


def _http_post_json_cached(url: str, payload: dict[str, Any], ttl_s: float) -> str:
    key = f"POST:{url}:{json.dumps(payload, sort_keys=True)}"
    hit = _cache_get(key)
    if hit is not None:
        return hit
    val = _http_post_json(url, payload)
    _cache_set(key, val, ttl_s)
    return val


PostJson = Callable[[str, dict[str, Any]], str]


def _ema(values: list[float], period: int) -> float | None:
    if len(values) < period or period <= 0:
        return None
    k = 2.0 / (period + 1)
    ema = sum(values[:period]) / period
    for v in values[period:]:
        ema = (v - ema) * k + ema
    return ema


def _parse_candles(payload: dict[str, Any], *, is_index: bool = False) -> list[dict[str, Any]]:
    """Parse Groww candles and diff cumulative intraday volume per IST day."""
    raw = payload.get("candles") or []
    rows: list[dict[str, Any]] = []
    prev_day: str | None = None
    prev_cum_vol = 0.0
    for item in raw:
        if not isinstance(item, list) or len(item) < 5:
            continue
        ts, o, h, l, c = item[0], item[1], item[2], item[3], item[4]
        vol_raw = item[5] if len(item) >= 6 else None
        if None in (ts, o, h, l, c):
            continue
        ts_sec = float(ts) / 1000.0 if float(ts) > 1e12 else float(ts)
        day_key = datetime.fromtimestamp(ts_sec, tz=IST).strftime("%Y-%m-%d")
        vol = 0.0 if (is_index or vol_raw is None) else max(0.0, float(vol_raw))
        if day_key != prev_day:
            vol_delta = vol
            prev_day = day_key
            prev_cum_vol = vol
        else:
            # Guard against occasional mid-day resets where Groww drops cum volume.
            vol_delta = vol - prev_cum_vol if vol >= prev_cum_vol else vol
            prev_cum_vol = vol
        rows.append(
            {
                "ts": ts_sec,
                "day": day_key,
                "open": float(o),
                "high": float(h),
                "low": float(l),
                "close": float(c),
                "vol": max(0.0, vol_delta),
            }
        )
    return rows


def _session_chg_pct(payload: dict[str, Any], candles: list[dict[str, Any]]) -> float | None:
    if payload.get("changePerc") is not None:
        return float(payload["changePerc"])
    if len(candles) < 2:
        return None
    last_day = candles[-1]["day"]
    prev_close = next((c["close"] for c in reversed(candles) if c["day"] != last_day), None)
    if prev_close is None:
        prev_close = float(payload["closingPrice"]) if payload.get("closingPrice") else candles[0]["open"]
    return ((candles[-1]["close"] - prev_close) / prev_close * 100.0) if prev_close > 0 else None


def _structure(candles: list[dict[str, Any]]) -> str:
    if len(candles) < 6:
        return "insufficient"
    recent = candles[-6:]
    left, right = recent[:3], recent[3:]
    lh, ll = max(c["high"] for c in left), min(c["low"] for c in left)
    rh, rl = max(c["high"] for c in right), min(c["low"] for c in right)
    if rh > lh and rl > ll:
        return "higher-high/higher-low"
    if rh < lh and rl < ll:
        return "lower-high/lower-low"
    return "mixed"


def _compute_book(book: dict[str, Any]) -> dict[str, Any]:
    def _sum_side(side: Any) -> float:
        if not isinstance(side, dict):
            return 0.0
        return sum(float(v.get("qty") or 0) for v in side.values() if isinstance(v, dict))

    bid_qty = _sum_side(book.get("buyBook"))
    ask_qty = _sum_side(book.get("sellBook"))
    if bid_qty <= 0 and ask_qty <= 0:
        return {"bid_qty": 0, "ask_qty": 0, "ratio": None, "note": "empty (market closed or illiquid)"}
    ratio = round(bid_qty / ask_qty, 2) if ask_qty > 0 else None
    return {"bid_qty": int(bid_qty), "ask_qty": int(ask_qty), "ratio": ratio, "note": "supporting only (can spoof)"}


def _parse_news(xml_text: str, limit: int = 5) -> list[dict[str, str]]:
    root = ET.fromstring(xml_text)
    out: list[dict[str, str]] = []
    for item in root.findall("./channel/item")[:limit]:
        title = " ".join((item.findtext("title") or "").split())[:160]
        pub = (item.findtext("pubDate") or "").strip()[:32]
        if title:
            out.append({"title": title, "published": pub})
    return out


def estimate_charges(
    entry: float,
    exit_price: float,
    qty: int,
    *,
    mode: str = "intraday",
    slippage_pct_per_leg: float = 0.05,
) -> dict[str, float]:
    """Estimate NSE equity statutory round-trip charges + slippage (INR)."""
    if entry <= 0 or exit_price <= 0 or qty <= 0:
        raise ValueError("entry, exit_price, and qty must be positive")
    buy_val = entry * qty
    sell_val = exit_price * qty
    turnover = buy_val + sell_val
    is_intraday = mode.strip().lower() != "delivery"
    if is_intraday:
        brokerage = min(20.0, buy_val * 0.0003) + min(20.0, sell_val * 0.0003)
        stt = sell_val * 0.00025
        stamp = buy_val * 0.00003
    else:
        brokerage = 0.0
        stt = turnover * 0.001
        stamp = buy_val * 0.00015
    exch_txn = turnover * 0.0000297
    sebi = turnover * 0.000001
    gst = (brokerage + exch_txn + sebi) * 0.18
    slippage = turnover * (max(0.0, slippage_pct_per_leg) / 100.0)
    total_cost = brokerage + stt + stamp + exch_txn + sebi + gst + slippage
    gross_pnl = (exit_price - entry) * qty
    return {
        "gross_pnl": round(gross_pnl, 2),
        "charges_and_slippage": round(total_cost, 2),
        "net_pnl": round(gross_pnl - total_cost, 2),
        "breakeven_per_share": round(total_cost / qty, 2),
    }


def _is_market_open_ist(now_ist: datetime) -> bool:
    if now_ist.weekday() >= 5:
        return False
    mins = now_ist.hour * 60 + now_ist.minute
    return (9 * 60 + 15) <= mins <= (15 * 60 + 30)


def _is_intraday_squareoff_ist(now_ist: datetime) -> bool:
    if now_ist.weekday() >= 5:
        return False
    mins = now_ist.hour * 60 + now_ist.minute
    return (15 * 60 + 5) <= mins <= (15 * 60 + 30)


def _parse_bought_at(bought_at: str | None) -> datetime | None:
    raw = (bought_at or "").strip()
    if not raw:
        return None
    try:
        dt = datetime.fromisoformat(raw.replace("Z", "+00:00"))
    except ValueError:
        return None
    return dt.replace(tzinfo=IST) if dt.tzinfo is None else dt.astimezone(IST)


def _format_elapsed(bought_dt: datetime | None, now_s: float) -> str | None:
    if bought_dt is None:
        return None
    delta_s = int(now_s - bought_dt.timestamp())
    if delta_s < 0:
        return None
    days, rem = divmod(delta_s, 86_400)
    hours, rem = divmod(rem, 3600)
    mins = rem // 60
    if days > 0:
        return f"{days}d {hours}h" if hours else f"{days}d"
    if hours > 0:
        return f"{hours}h {mins}m" if mins else f"{hours}h"
    return f"{mins}m"


def _infer_is_long(entry: float | None, stop: float | None, target: float | None, mode: str = "intraday") -> bool:
    if mode.strip().lower() == "delivery":
        return True  # NSE cash delivery holdings cannot be held short overnight.
    if entry is None:
        return True
    if target is not None and target != entry:
        return target > entry
    if stop is not None and stop != entry:
        return stop < entry
    return True


def compute_holding_advice(
    *,
    price: float,
    entry: float,
    stop: float | None = None,
    target: float | None = None,
    mode: str = "intraday",
    bought_at: str | None = None,
    score: int = 0,
    vwap: float | None = None,
    ema21: float | None = None,
    sess_low: float | None = None,
    stale: bool = False,
    market_open: bool = True,
    now_s: float | None = None,
    net_pnl: float | None = None,
    breakeven_per_share: float | None = None,
) -> dict[str, Any]:
    """Deterministic position action + holding-duration advice for a bought stock."""
    now = time.time() if now_s is None else now_s
    now_ist = datetime.fromtimestamp(now, tz=IST)
    is_intraday = mode.strip().lower() != "delivery"
    is_long = _infer_is_long(entry, stop, target, mode)
    dir_score = score if is_long else -score
    pnl_pct = ((price - entry) / entry * 100.0) if is_long else ((entry - price) / entry * 100.0)
    be_shift = breakeven_per_share or 0.0
    be_price = round(entry + be_shift if is_long else entry - be_shift, 2)
    above_vwap = ((price >= vwap) if is_long else (price <= vwap)) if vwap else None
    sq_soon = is_intraday and market_open and _is_intraday_squareoff_ist(now_ist)
    bought_dt = _parse_bought_at(bought_at)
    elapsed = _format_elapsed(bought_dt, now)
    days_held = max(0.0, (now - bought_dt.timestamp()) / 86_400.0) if bought_dt else None
    exit_by_ist = "15:15 IST" if is_intraday else None

    breached_stop = stop is not None and ((price <= stop) if is_long else (price >= stop))
    hit_target = target is not None and ((price >= target) if is_long else (price <= target))
    suggested_stop: float | None = stop

    if breached_stop:
        action, conf = "ESCAPE", "High"
        duration = "Exit now — stop loss breached"
        reason = f"price {round(price, 2)} crossed stop {stop}"
    elif hit_target:
        action, conf = "TAKE PROFIT", "High"
        trail = round(price * (0.995 if is_long else 1.005), 2)
        suggested_stop = trail
        duration = "Exit now or trail tightly — target hit"
        reason = f"price {round(price, 2)} reached target {target}"
    elif sq_soon:
        action = "TAKE PROFIT" if ((net_pnl is not None and net_pnl > 0) or pnl_pct > 0.2) else "TIGHTEN STOP"
        conf = "High"
        suggested_stop = be_price if pnl_pct > 0.25 else (round(vwap, 2) if vwap else stop)
        duration = "Exit before 15:15 IST auto-square-off"
        reason = "intraday square-off window open (15:05–15:30 IST)"
    elif dir_score <= -3:
        action = "ESCAPE"
        conf = "High" if dir_score <= -4 else "Medium"
        suggested_stop = round(vwap, 2) if vwap else stop
        duration = "Exit now — trend & momentum broke against position"
        reason = f"signal score {dir_score} against position"
    elif is_intraday:
        if dir_score >= 2 and above_vwap is not False:
            action = "HOLD"
            conf = "High" if dir_score >= 4 else "Medium"
            if pnl_pct >= 0.8:
                suggested_stop = be_price
            elif suggested_stop is None:
                cands = [x for x in (vwap, sess_low if is_long else None) if x is not None]
                suggested_stop = round(min(cands), 2) if (cands and is_long) else None
            duration = "Hold intraday until 15:15 IST or VWAP/stop break"
            reason = f"intraday trend intact (score {dir_score}, {pnl_pct:+.2f}%)"
        elif pnl_pct >= 0.5 and dir_score < 2:
            action, conf = "TIGHTEN STOP", "Medium"
            suggested_stop = (
                be_price if is_long and vwap and be_price >= vwap else (round(vwap, 2) if vwap else be_price)
            )
            duration = "Trail stop to lock gains; reassess in 15–30 min"
            reason = f"profit {pnl_pct:+.2f}% with fading momentum (score {dir_score})"
        else:
            action, conf = "TIGHTEN STOP", "Low" if abs(dir_score) <= 1 else "Medium"
            suggested_stop = round(vwap, 2) if vwap else stop
            duration = "Review within 15–30 min — momentum mixed; exit on stop/VWAP break"
            reason = f"mixed intraday signals (score {dir_score}, {pnl_pct:+.2f}%)"
    else:
        anchor = round(ema21, 2) if ema21 is not None else (round(vwap, 2) if vwap is not None else stop)
        if dir_score >= 2 and above_vwap is not False:
            action = "HOLD"
            conf = "High" if dir_score >= 4 else "Medium"
            if pnl_pct >= 2.5:
                suggested_stop = be_price
            elif suggested_stop is None and anchor is not None:
                suggested_stop = anchor
            if days_held is not None and days_held >= 10:
                duration = f"Review position — trend intact after {elapsed}; trail stop vs {anchor}"
            else:
                duration = (
                    f"Hold swing (1–2 weeks) while daily trend holds above {anchor}"
                    if is_long
                    else f"Hold swing while trend stays below {anchor}"
                )
            reason = f"delivery trend constructive (score {dir_score}, {pnl_pct:+.2f}%)"
        elif pnl_pct >= 2.0 and dir_score <= 1:
            action, conf = "TIGHTEN STOP", "Medium"
            suggested_stop = be_price
            duration = "Trail stop to breakeven; review over next 1–3 sessions"
            reason = f"gain {pnl_pct:+.2f}% with softer momentum (score {dir_score})"
        elif dir_score <= -1:
            action, conf = "TIGHTEN STOP", "Medium"
            suggested_stop = round(ema21, 2) if ema21 is not None else stop
            duration = "Caution — review at next session close; tighten stop"
            reason = f"momentum weakening (score {dir_score}, {pnl_pct:+.2f}%)"
        else:
            action, conf = "HOLD", "Low"
            duration = "Hold cautiously (1–3 sessions); confirm at daily close vs EMA21"
            reason = f"neutral trend (score {dir_score}, {pnl_pct:+.2f}%)"

    # Never suggest loosening an explicit stop loss.
    if stop is not None and suggested_stop is not None:
        suggested_stop = round(max(suggested_stop, stop) if is_long else min(suggested_stop, stop), 2)
    if stale and not (breached_stop or hit_target):
        conf = "Low"
        if not duration.startswith("Exit now"):
            duration = f"Market closed (last session): {duration}"

    return {
        "position_action": action,
        "confidence": conf,
        "hold_duration": duration,
        "exit_by_ist": exit_by_ist,
        "suggested_stop": suggested_stop,
        "elapsed": elapsed,
        "pnl_pct": round(pnl_pct, 2),
        "squareoff_soon": sq_soon,
        "reason": reason,
    }


def search_stocks(query: str, *, fetcher: FetchText = _http_get) -> dict[str, Any]:
    q = (query or "").strip()
    if not q:
        return {"ok": False, "error": "query is required"}
    url = (
        "https://groww.in/v1/api/search/v3/query/global/st_p_query"
        f"?entity_type=stocks&page=0&query={urllib.parse.quote(q)}&size=10&web=true"
    )
    data = json.loads(fetcher(url))
    items = ((data.get("data") or {}).get("content") or [])[:10]
    results = [
        {"symbol": it.get("nse_scrip_code") or it.get("bse_scrip_code") or "", "title": it.get("title") or ""}
        for it in items
        if isinstance(it, dict) and (it.get("nse_scrip_code") or it.get("title"))
    ]
    return {"ok": True, "query": q, "results": results}


def analyze_stock(
    symbol: str,
    *,
    interval: int = 5,
    entry: float | None = None,
    stop: float | None = None,
    target: float | None = None,
    qty: int | None = None,
    mode: str = "intraday",
    bought_at: str | None = None,
    fetcher: FetchText = _http_get,
    now_ts: float | None = None,
) -> dict[str, Any]:
    """Fetch live NSE data concurrently and compute all 6 trading co-pilot signals."""
    sym = normalize_symbol(symbol)
    if interval not in _VALID_INTERVALS:
        interval = 5
    now_s = time.time() if now_ts is None else now_ts
    # Bucket candle bounds to 15s when using live default fetcher so NIFTY & repeat polls share cache.
    bucket_s = int(now_s // 15) * 15 if fetcher is _http_get else int(now_s)
    now_ms = bucket_s * 1000
    days_back = 180 if interval == 1440 else (30 if interval == 60 else 7)
    start_ms = now_ms - days_back * 86_400 * 1000

    urls = {
        "quote": f"https://groww.in/v1/api/stocks_data/v1/tr_live_prices/exchange/NSE/segment/CASH/{sym}/latest",
        "book": f"https://groww.in/v1/api/stocks_data/v1/tr_live_book/exchange/NSE/segment/CASH/{sym}/latest",
        "candles": (
            f"https://groww.in/v1/api/charting_service/v4/chart/exchange/NSE/segment/CASH/{sym}"
            f"?startTimeInMillis={start_ms}&endTimeInMillis={now_ms}&intervalInMinutes={interval}"
        ),
        "nifty_candles": (
            "https://groww.in/v1/api/charting_service/v4/chart/exchange/NSE/segment/CASH/NIFTY"
            f"?startTimeInMillis={start_ms}&endTimeInMillis={now_ms}&intervalInMinutes={interval}"
        ),
        "news": f"https://news.google.com/rss/search?q={urllib.parse.quote(sym)}+NSE+stock+when:14d&hl=en-IN&gl=IN&ceid=IN:en",
    }

    ttls = {
        "quote": _QUOTE_TTL_S,
        "book": _QUOTE_TTL_S,
        "candles": _CANDLE_TTL_S,
        "nifty_candles": _CANDLE_TTL_S,
        "news": _NEWS_TTL_S,
    }
    use_cache = fetcher is _http_get
    raw: dict[str, str] = {}
    errors: dict[str, str] = {}
    futs = {
        k: _EXECUTOR.submit(_http_get_cached, u, ttls[k]) if use_cache else _EXECUTOR.submit(fetcher, u)
        for k, u in urls.items()
    }
    for k, f in futs.items():
        try:
            raw[k] = f.result()
        except Exception as exc:
            errors[k] = f"{type(exc).__name__}: {exc}"[:120]

    is_index = sym == "NIFTY"
    quote = json.loads(raw["quote"]) if "quote" in raw and not is_index else {}
    book_raw = json.loads(raw["book"]) if "book" in raw and not is_index else {}
    c_payload = json.loads(raw["candles"]) if "candles" in raw else {}
    n_payload = json.loads(raw["nifty_candles"]) if "nifty_candles" in raw else {}
    news = _parse_news(raw["news"]) if "news" in raw else []

    candles = _parse_candles(c_payload, is_index=is_index)
    n_candles = _parse_candles(n_payload, is_index=True)
    if not candles and not quote:
        return {"ok": False, "symbol": sym, "error": "no live data returned", "errors": errors}

    # Latest session slice (grouped by IST day).
    sess_day = candles[-1]["day"] if candles else None
    sess = [c for c in candles if c["day"] == sess_day] if sess_day else []
    closes = [c["close"] for c in candles]

    price = float(quote["ltp"]) if quote.get("ltp") else (candles[-1]["close"] if candles else 0.0)
    day_chg_pct = (
        float(quote["dayChangePerc"])
        if quote.get("dayChangePerc") is not None
        else (_session_chg_pct(c_payload, candles) or 0.0)
    )
    quote_vwap = float(quote["vwapPrice"]) if quote.get("vwapPrice") else None
    tot_vol = sum(c["vol"] for c in sess)
    calc_vwap = (
        sum(((c["high"] + c["low"] + c["close"]) / 3.0) * c["vol"] for c in sess) / tot_vol if tot_vol > 0 else None
    )
    vwap = quote_vwap or (round(calc_vwap, 2) if calc_vwap else None)

    ema9 = _ema(closes, 9)
    ema21 = _ema(closes, 21)
    struct = _structure(sess if len(sess) >= 6 else candles)

    green_vol = sum(c["vol"] for c in sess if c["close"] > c["open"])
    red_vol = sum(c["vol"] for c in sess if c["close"] < c["open"])
    vol_ratio = round(green_vol / red_vol, 2) if red_vol > 0 else (None if green_vol == 0 else 9.99)

    book_info = (
        _compute_book(book_raw) if not is_index else {"bid_qty": 0, "ask_qty": 0, "ratio": None, "note": "index"}
    )

    # Always derive NIFTY50 from its chart candles (Groww's tr_live_prices/NIFTY endpoint can be stale).
    nifty_price = n_candles[-1]["close"] if n_candles else None
    nifty_chg_pct = _session_chg_pct(n_payload, n_candles) if n_candles else None
    nifty_ema9 = _ema([c["close"] for c in n_candles], 9)
    nifty_ema21 = _ema([c["close"] for c in n_candles], 21)
    if nifty_ema9 is not None and nifty_ema21 is not None:
        nifty_ctx = "supporting" if nifty_ema9 > nifty_ema21 else ("dragging" if nifty_ema9 < nifty_ema21 else "flat")
    elif nifty_chg_pct is not None:
        nifty_ctx = "supporting" if nifty_chg_pct > 0.1 else ("dragging" if nifty_chg_pct < -0.1 else "flat")
    else:
        nifty_ctx = "unknown"

    rel_strength = round(day_chg_pct - nifty_chg_pct, 2) if nifty_chg_pct is not None else None

    # Data freshness + frozen/stuck-price detection (IST).
    now_ist = datetime.fromtimestamp(now_s, tz=IST)
    q_ts = quote.get("lastTradeTime")
    last_ts = float(q_ts) if q_ts else (candles[-1]["ts"] if candles else 0.0)
    if last_ts > 1e12:
        last_ts /= 1000.0
    age_min = round((now_s - last_ts) / 60.0, 1) if last_ts > 0 else None
    market_open = _is_market_open_ist(now_ist)
    is_frozen = False
    if not is_index and len(sess) >= 2:
        tail = sess[-3:]
        hi_w = max(c["high"] for c in tail)
        lo_w = min(c["low"] for c in tail)
        last_c = tail[-1]
        if (last_c["close"] > 0 and (hi_w - lo_w) / last_c["close"] <= 0.0005) or (
            last_c["high"] <= last_c["low"] and last_c["vol"] <= 10
        ):
            is_frozen = True
    stale = (not market_open) or age_min is None or age_min > (5.0 if not is_index else 15.0)
    last_ist = datetime.fromtimestamp(last_ts, tz=IST).strftime("%Y-%m-%d %H:%M IST") if last_ts > 0 else "unknown"

    # Deterministic 6-signal scoring (transparent evidence, never guesswork).
    score = 0
    if vwap and price > vwap:
        score += 1
    elif vwap and price < vwap:
        score -= 1
    if ema9 is not None and ema21 is not None:
        score += 1 if ema9 > ema21 else (-1 if ema9 < ema21 else 0)
    if struct == "higher-high/higher-low":
        score += 1
    elif struct == "lower-high/lower-low":
        score -= 1
    if vol_ratio is not None:
        score += 1 if vol_ratio >= 1.25 else (-1 if vol_ratio <= 0.8 else 0)
    if rel_strength is not None:
        score += 1 if rel_strength >= 0.3 else (-1 if rel_strength <= -0.3 else 0)

    if (stale or is_frozen) and not entry:
        verdict = "NEUTRAL"
        confidence = "Low"
    elif is_frozen and score >= 3:
        verdict = "NEUTRAL"
        confidence = "Low"
    elif score >= 3:
        verdict = "BULLISH"
        confidence = "High" if score >= 4 else "Medium"
    elif score <= -3:
        verdict = "BEARISH"
        confidence = "High" if score <= -4 else "Medium"
    else:
        verdict = "NEUTRAL"
        confidence = "Low" if abs(score) <= 1 else "Medium"

    sess_low = min((c["low"] for c in sess), default=None)
    sess_high = max((c["high"] for c in sess), default=None)
    invalidation = None
    if verdict == "BULLISH":
        invalidation = round(min(x for x in (vwap, sess_low) if x is not None), 2) if (vwap or sess_low) else None
    elif verdict == "BEARISH":
        invalidation = round(max(x for x in (vwap, sess_high) if x is not None), 2) if (vwap or sess_high) else None

    out: dict[str, Any] = {
        "ok": True,
        "symbol": sym,
        "interval_min": interval,
        "price": round(price, 2),
        "day_chg_pct": round(day_chg_pct, 2),
        "market_open": market_open,
        "stale": stale,
        "frozen": is_frozen,
        "last_data_ist": last_ist,
        "signals": {
            "trend_vwap": {
                "vwap": round(vwap, 2) if vwap is not None else None,
                "vs_vwap_pct": round((price - vwap) / vwap * 100.0, 2) if vwap else None,
                "ema9": round(ema9, 2) if ema9 is not None else None,
                "ema21": round(ema21, 2) if ema21 is not None else None,
                "structure": struct,
                "session_low": round(sess_low, 2) if sess_low is not None else None,
                "session_high": round(sess_high, 2) if sess_high is not None else None,
            },
            "volume_pressure": {
                "green_vol": int(green_vol),
                "red_vol": int(red_vol),
                "green_red_ratio": vol_ratio,
            },
            "order_book": book_info,
            "relative_strength_vs_nifty_pct": rel_strength,
            "market_context": {
                "nifty50": round(nifty_price, 2) if nifty_price is not None else None,
                "nifty_chg_pct": round(nifty_chg_pct, 2) if nifty_chg_pct is not None else None,
                "nifty_trend": nifty_ctx,
            },
            "news": news,
        },
        "score": score,
        "verdict": verdict,
        "confidence": confidence,
        "invalidation": invalidation,
        "note": (
            "WAIT / SKIP: price frozen/illiquid — no active upward movement"
            if is_frozen
            else ("WAIT / SKIP: market closed or data stale" if stale else "read-only analysis (no order placed)")
        ),
    }
    if entry and qty:
        costs = estimate_charges(entry, price, qty, mode=mode)
        out["trade_costs"] = costs
        if target:
            out["target_net_pnl"] = estimate_charges(entry, target, qty, mode=mode)["net_pnl"]
        if stop:
            risk = abs(entry - stop) * qty
            out["position_risk_inr"] = round(risk, 2)
    else:
        costs = None
    if entry:
        out["entry"] = round(entry, 2)
        if stop is not None:
            out["stop"] = round(stop, 2)
        if target is not None:
            out["target"] = round(target, 2)
        out["mode"] = mode
        out["holding_advice"] = compute_holding_advice(
            price=price,
            entry=entry,
            stop=stop,
            target=target,
            mode=mode,
            bought_at=bought_at,
            score=score,
            vwap=vwap,
            ema21=ema21,
            sess_low=sess_low,
            stale=stale,
            market_open=market_open,
            now_s=now_s,
            net_pnl=costs["net_pnl"] if costs else None,
            breakeven_per_share=costs["breakeven_per_share"] if costs else None,
        )
    if errors:
        out["partial_errors"] = errors
    return out


# ---------------------------------------------------------------------------
# Continuous real-time monitor bridge (`~/.voxis/nse-status.json`)
# ---------------------------------------------------------------------------

_MAX_ALERTS = 30
_PRICE_ALERT_PCT = 0.5
_CHART_HOST_RE = re.compile(
    r"\b(groww|kite|zerodha|tradingview|upstox|angel\s*one|moneycontrol|yahoo\s+finance)\b", re.I
)
_TITLE_SYM_RE = re.compile(r"\b(NSE[:\s]+)?([A-Z][A-Z0-9&-]{1,19})\b")
_TITLE_STOP = frozenset(
    {
        "NSE",
        "BSE",
        "LIVE",
        "CHART",
        "CHARTS",
        "STOCK",
        "SHARE",
        "PRICE",
        "TODAY",
        "GROWW",
        "KITE",
        "ZERODHA",
        "UPSTOX",
        "TRADINGVIEW",
        "MONEYCONTROL",
        "ANGEL",
        "ONE",
        "YAHOO",
        "FINANCE",
        "CHROME",
        "BRAVE",
        "EDGE",
        "FIREFOX",
        "BUY",
        "SELL",
        "INR",
        "USD",
        "NEW",
        "TAB",
        "OPEN",
        "HIGH",
        "LOW",
        "CLOSE",
        "VOLUME",
        "MARKET",
        "ORDER",
        "ORDERS",
        "HOLDINGS",
        "POSITIONS",
        "WATCHLIST",
        "NIFTY",
        "BANKNIFTY",
        "SENSEX",
        "IPO",
        "GMP",
        "ETF",
        "SIP",
        "EMI",
        "GDP",
        "RBI",
        "SEBI",
        "GST",
        "NAV",
        "EPS",
        "FAQ",
        "IST",
        "LTD",
    }
)


def default_status_path() -> Path:
    return Path.home() / ".voxis" / "nse-status.json"


_MAX_SEEN_HEADLINES = 40


def _norm_headline(title: str) -> str:
    return " ".join((title or "").strip().lower().split())


def _empty_status() -> dict[str, Any]:
    return {
        "version": 1,
        "updated_ist": "",
        "watchlist": {},
        "snapshots": {},
        "alerts": [],
        "market_scan": {},
        "seen_headlines": {},
    }


def load_status(path: Path | None = None) -> dict[str, Any]:
    p = (Path(path) if path is not None else default_status_path()).resolve()
    try:
        st = p.stat()
        sig = (st.st_mtime_ns, st.st_size)
    except OSError:
        with _STATUS_CACHE_LOCK:
            _STATUS_CACHE.pop(p, None)
        return _empty_status()
    with _STATUS_CACHE_LOCK:
        cached = _STATUS_CACHE.get(p)
        if cached is not None and cached[0] == sig:
            return copy.deepcopy(cached[1])
    try:
        data = json.loads(p.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return _empty_status()
    if not isinstance(data, dict):
        return _empty_status()
    normalized = {
        "version": int(data.get("version") or 1),
        "updated_ist": str(data.get("updated_ist") or ""),
        "watchlist": data.get("watchlist") if isinstance(data.get("watchlist"), dict) else {},
        "snapshots": data.get("snapshots") if isinstance(data.get("snapshots"), dict) else {},
        "alerts": data.get("alerts") if isinstance(data.get("alerts"), list) else [],
        "market_scan": data.get("market_scan") if isinstance(data.get("market_scan"), dict) else {},
        "seen_headlines": data.get("seen_headlines") if isinstance(data.get("seen_headlines"), dict) else {},
    }
    with _STATUS_CACHE_LOCK:
        _STATUS_CACHE[p] = (sig, copy.deepcopy(normalized))
    return normalized


def save_status(status: dict[str, Any], path: Path | None = None) -> None:
    p = (Path(path) if path is not None else default_status_path()).resolve()
    p.parent.mkdir(parents=True, exist_ok=True)
    status["updated_ist"] = datetime.now(tz=IST).strftime("%Y-%m-%d %H:%M:%S IST")
    status["alerts"] = list(status.get("alerts") or [])[-_MAX_ALERTS:]
    payload = json.dumps(status, indent=2, ensure_ascii=False, sort_keys=True)
    fd, tmp = tempfile.mkstemp(prefix=".nse-status-", suffix=".tmp", dir=str(p.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as fp:
            fp.write(payload)
        for attempt in range(3):
            try:
                os.replace(tmp, p)
                break
            except PermissionError:
                if attempt == 2:
                    raise
                time.sleep(0.02)
        try:
            st = p.stat()
            with _STATUS_CACHE_LOCK:
                _STATUS_CACHE[p] = ((st.st_mtime_ns, st.st_size), copy.deepcopy(status))
        except OSError:
            pass
    except Exception:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def update_status(mutator: Callable[[dict[str, Any]], Any], path: Path | None = None) -> Any:
    """Serialize read-modify-write updates to nse-status.json inside this process."""
    with _STATUS_IO_LOCK:
        st = load_status(path)
        before = copy.deepcopy(st)
        result = mutator(st)
        if st != before:
            save_status(st, path)
        return result


def _merge_meta(
    prev: dict[str, Any],
    *,
    interval: int | None = None,
    entry: float | None = None,
    stop: float | None = None,
    target: float | None = None,
    qty: int | None = None,
    mode: str | None = None,
    bought_at: str | None = None,
) -> dict[str, Any]:
    bought_val = (bought_at or "").strip() or None
    eff_mode = (mode or prev.get("mode") or "intraday").strip().lower()
    default_iv = 1440 if eff_mode == "delivery" else 5
    return {
        "interval": int(interval if interval is not None else (prev.get("interval") or default_iv)),
        "entry": entry if entry is not None else prev.get("entry"),
        "stop": stop if stop is not None else prev.get("stop"),
        "target": target if target is not None else prev.get("target"),
        "qty": qty if qty is not None else prev.get("qty"),
        "mode": eff_mode,
        "bought_at": bought_val if bought_val is not None else prev.get("bought_at"),
    }


def merge_watchlist_entry(
    symbol: str,
    *,
    interval: int | None = None,
    entry: float | None = None,
    stop: float | None = None,
    target: float | None = None,
    qty: int | None = None,
    mode: str | None = None,
    bought_at: str | None = None,
    path: Path | None = None,
) -> dict[str, Any]:
    sym = normalize_symbol(symbol)
    has_pos = entry is not None or qty is not None or bool((bought_at or "").strip())

    def _upsert(st: dict[str, Any]) -> dict[str, Any]:
        prev = st["watchlist"].get(sym) or {}
        merged = _merge_meta(
            prev, interval=interval, entry=entry, stop=stop, target=target, qty=qty, mode=mode, bought_at=bought_at
        )
        merged["held"] = bool(has_pos or prev.get("held"))
        st["watchlist"][sym] = merged
        return merged

    return update_status(_upsert, path)


def remove_watchlist_entry(symbol: str = "all", *, path: Path | None = None) -> list[str]:
    target_sym = (symbol or "all").strip()

    def _remove(st: dict[str, Any]) -> list[str]:
        if target_sym.lower() == "all":
            st["watchlist"].clear()
        else:
            st["watchlist"].pop(normalize_symbol(target_sym), None)
        return list(st["watchlist"].keys())

    return update_status(_remove, path)


def resolve_meta(
    symbol: str,
    *,
    interval: int | None = None,
    entry: float | None = None,
    stop: float | None = None,
    target: float | None = None,
    qty: int | None = None,
    mode: str | None = None,
    bought_at: str | None = None,
    path: Path | None = None,
) -> dict[str, Any]:
    prev = (load_status(path).get("watchlist") or {}).get(normalize_symbol(symbol)) or {}
    return _merge_meta(
        prev, interval=interval, entry=entry, stop=stop, target=target, qty=qty, mode=mode, bought_at=bought_at
    )


def detect_symbol_from_titles(titles: list[str]) -> str | None:
    """Conservatively detect an active NSE symbol only from real broker/chart window titles."""
    for title in titles:
        if not title or not _CHART_HOST_RE.search(title):
            continue
        if re.search(r"\bNIFTY\s*50\b", title, re.I):
            return "NIFTY"
        for m in _TITLE_SYM_RE.finditer(title):
            has_prefix = bool(m.group(1))
            cand = m.group(2).strip("-&")
            min_len = 2 if has_prefix else 3
            if cand and cand not in _TITLE_STOP and _SYM_RE.match(cand) and len(cand) >= min_len:
                return cand
    return None


def _norm_header(name: str) -> str:
    return re.sub(r"[^a-z0-9]+", " ", (name or "").strip().lower()).strip()


def _parse_float(raw: Any) -> float | None:
    s = str(raw if raw is not None else "").replace(",", "").replace("₹", "").strip()
    if not s:
        return None
    try:
        v = float(s)
        return v if v > 0 else None
    except ValueError:
        return None


def parse_holdings_csv(csv_text: str) -> tuple[list[dict[str, Any]], list[str]]:
    """Parse broker holdings CSV exports (Groww, Zerodha Kite, Upstox, Angel One, or generic)."""
    aliases = {
        "symbol": ("symbol", "trading symbol", "tradingsymbol", "instrument", "nse symbol", "stock symbol", "scrip"),
        "qty": ("qty", "quantity", "shares", "total qty", "available qty", "net qty", "holding qty"),
        "entry": (
            "avg price",
            "average price",
            "buy avg",
            "avg cost",
            "average cost",
            "entry",
            "buy price",
            "cost price",
        ),
        "stop": ("stop", "stop loss", "sl"),
        "target": ("target", "tp"),
        "mode": ("mode", "product", "product type"),
        "bought_at": ("bought at", "buy date", "date", "purchase date"),
    }
    reader = csv.DictReader(io.StringIO(csv_text.lstrip("\ufeff")))
    if not reader.fieldnames:
        return [], ["missing CSV header row"]
    header_map = {_norm_header(h): h for h in reader.fieldnames if h}

    def _pick(row: dict[str, Any], field: str) -> Any:
        for alias in aliases[field]:
            orig = header_map.get(alias)
            if orig is not None and row.get(orig) not in (None, ""):
                return row.get(orig)
        return None

    imported: list[dict[str, Any]] = []
    skipped: list[str] = []
    for idx, row in enumerate(reader, start=2):
        raw_sym = str(_pick(row, "symbol") or "").strip()
        if not raw_sym:
            skipped.append(f"row {idx}: missing symbol")
            continue
        try:
            sym = normalize_symbol(raw_sym)
        except ValueError:
            skipped.append(f"row {idx}: invalid symbol {raw_sym!r}")
            continue
        qty_f = _parse_float(_pick(row, "qty"))
        entry_f = _parse_float(_pick(row, "entry"))
        qty_i = int(round(qty_f)) if qty_f is not None else 0
        if qty_i <= 0 or entry_f is None:
            skipped.append(f"row {idx} ({sym}): missing positive whole qty/entry")
            continue
        raw_mode = str(_pick(row, "mode") or "delivery").strip().lower()
        mode = "intraday" if raw_mode in ("intraday", "mis") else "delivery"
        bought_raw = str(_pick(row, "bought_at") or "").strip() or None
        imported.append(
            {
                "symbol": sym,
                "qty": qty_i,
                "entry": round(entry_f, 2),
                "stop": _parse_float(_pick(row, "stop")),
                "target": _parse_float(_pick(row, "target")),
                "mode": mode,
                "bought_at": bought_raw,
                "held": True,
            }
        )
    return imported, skipped


def import_holdings_csv(csv_path: str | Path, *, status_path: Path | None = None) -> dict[str, Any]:
    """Read a local broker holdings CSV (read-only) and merge positions into Voxis's watchlist."""
    p = Path(csv_path)
    if p.suffix.lower() != ".csv":
        return {"ok": False, "error": "holdings file must be a .csv export"}
    try:
        text = p.read_text(encoding="utf-8-sig")
    except OSError as exc:
        return {"ok": False, "error": f"could not read CSV: {exc}"}
    rows, skipped = parse_holdings_csv(text)
    if not rows:
        return {"ok": False, "error": "no valid holdings rows found", "skipped": skipped}

    def _apply(st: dict[str, Any]) -> None:
        for item in rows:
            sym = item["symbol"]
            prev = st["watchlist"].get(sym) or {}
            st["watchlist"][sym] = {
                "interval": int(prev.get("interval") or (5 if item["mode"] == "intraday" else 1440)),
                "entry": item["entry"],
                "qty": item["qty"],
                "stop": item["stop"] if item["stop"] is not None else prev.get("stop"),
                "target": item["target"] if item["target"] is not None else prev.get("target"),
                "mode": item["mode"],
                "bought_at": item["bought_at"] or prev.get("bought_at"),
                "held": True,
            }

    update_status(_apply, status_path)
    return {"ok": True, "imported": [r["symbol"] for r in rows], "count": len(rows), "skipped": skipped}


def list_positions(status: dict[str, Any]) -> dict[str, Any]:
    """Return only bought positions (held=True or entry/qty recorded) paired with latest advice."""
    wl = status.get("watchlist") or {}
    snaps = status.get("snapshots") or {}
    out: list[dict[str, Any]] = []
    for sym, meta in wl.items():
        if not isinstance(meta, dict):
            continue
        if not (meta.get("held") or meta.get("entry") is not None or meta.get("qty") is not None):
            continue
        snap = snaps.get(sym) or {}
        out.append(
            {
                "symbol": sym,
                "position": meta,
                "price": snap.get("price"),
                "day_chg_pct": snap.get("day_chg_pct"),
                "stale": snap.get("stale"),
                "last_data_ist": snap.get("last_data_ist"),
                "trade_costs": snap.get("trade_costs"),
                "holding_advice": snap.get("holding_advice"),
            }
        )
    return {"updated_ist": status.get("updated_ist", ""), "count": len(out), "positions": out}


def detect_alert_changes(
    prev: dict[str, Any] | None,
    cur: dict[str, Any],
    *,
    entry: float | None = None,
    stop: float | None = None,
    target: float | None = None,
    mode: str = "intraday",
    seen_titles: set[str] | None = None,
) -> list[str]:
    """Return concise alert strings only when a meaningful market event changes."""
    if not cur.get("ok"):
        return []
    sym = cur.get("symbol", "?")
    price = float(cur.get("price") or 0.0)
    verdict = str(cur.get("verdict") or "NEUTRAL")
    vwap = ((cur.get("signals") or {}).get("trend_vwap") or {}).get("vwap")
    inval = cur.get("invalidation")
    cur_adv = cur.get("holding_advice") if isinstance(cur.get("holding_advice"), dict) else None
    is_long = _infer_is_long(entry, stop, target, mode or str(cur.get("mode") or "intraday"))
    alerts: list[str] = []

    prev_ok = bool(prev and prev.get("ok"))
    prev_price = float(prev.get("price") or 0.0) if prev_ok else 0.0
    prev_stop = prev.get("stop") if prev_ok and prev.get("stop") is not None else stop
    prev_target = prev.get("target") if prev_ok and prev.get("target") is not None else target
    if stop is not None and entry is not None and price > 0:
        breached = (price <= stop) if is_long else (price >= stop)
        prev_breached = (
            prev_price > 0
            and prev_stop is not None
            and ((prev_price <= prev_stop) if is_long else (prev_price >= prev_stop))
        )
        if breached and not prev_breached:
            alerts.append(f"{sym} ESCAPE: price {price} breached stop {stop}")
    if target is not None and entry is not None and price > 0:
        hit = (price >= target) if is_long else (price <= target)
        prev_hit = (
            prev_price > 0
            and prev_target is not None
            and ((prev_price >= prev_target) if is_long else (prev_price <= prev_target))
        )
        if hit and not prev_hit:
            alerts.append(f"{sym} TARGET HIT: price {price} reached {target}")

    if not prev_ok:
        if cur.get("stale"):
            return alerts
        if cur_adv:
            alerts.append(f"{sym} {cur_adv['position_action']} @ {price}: {cur_adv['hold_duration']}")
        else:
            alerts.append(f"{sym} live watch started: {verdict} @ {price} (VWAP {vwap})")
        return alerts

    prev_verdict = str(prev.get("verdict") or "NEUTRAL")
    prev_vwap = ((prev.get("signals") or {}).get("trend_vwap") or {}).get("vwap")
    prev_adv = prev.get("holding_advice") if isinstance(prev.get("holding_advice"), dict) else None
    if cur_adv:
        if cur_adv.get("squareoff_soon") and not (prev_adv and prev_adv.get("squareoff_soon")):
            alerts.append(
                f"{sym} square-off warning: {cur_adv['hold_duration']} (suggested stop {cur_adv.get('suggested_stop')})"
            )
        if prev_adv and prev_adv.get("position_action") != cur_adv.get("position_action"):
            alerts.append(
                f"{sym} action flip: {prev_adv.get('position_action')} -> {cur_adv['position_action']} @ {price} "
                f"(stop {cur_adv.get('suggested_stop')}; {cur_adv['hold_duration']})"
            )
    if prev.get("stale") and not cur.get("stale"):
        alerts.append(f"{sym} market data is now LIVE: {verdict} @ {price}")
    if prev_verdict != verdict:
        alerts.append(f"{sym} verdict flip: {prev_verdict} -> {verdict} @ {price} (inval {inval})")
    if vwap and prev_vwap and prev_price > 0 and price > 0:
        if prev_price <= prev_vwap and price > vwap:
            alerts.append(f"{sym} crossed ABOVE VWAP {vwap} (now {price})")
        elif prev_price >= prev_vwap and price < vwap:
            alerts.append(f"{sym} crossed BELOW VWAP {vwap} (now {price})")
    if prev_price > 0 and price > 0:
        pct = (price - prev_price) / prev_price * 100.0
        if abs(pct) >= _PRICE_ALERT_PCT:
            direction = "up" if pct > 0 else "down"
            alerts.append(f"{sym} moved {direction} {abs(pct):.2f}% ({prev_price} -> {price})")

    prev_titles = {
        _norm_headline(n.get("title") or "")
        for n in ((prev.get("signals") or {}).get("news") or [])
        if isinstance(n, dict) and n.get("title")
    }
    if seen_titles:
        prev_titles.update(_norm_headline(t) for t in seen_titles if t)
    if not cur.get("stale"):
        cur_news = (cur.get("signals") or {}).get("news") or []
        for item in cur_news:
            title = item.get("title") if isinstance(item, dict) else ""
            if title and _norm_headline(title) not in prev_titles:
                alerts.append(f"{sym} news: {title[:110]}")
                break
    return alerts


_ALL_STOCKS_URL = "https://groww.in/v1/api/stocks_data/v1/all_stocks"
_SCAN_ALERT_CHG_PCT = 3.0
_SCAN_DELTA_ALERT_PCT = 1.5


def scan_market(
    *,
    limit: int = 5,
    size: int = 500,
    pages: int = 1,
    min_volume: int = 50_000,
    poster: PostJson = _http_post_json,
    now_ts: float | None = None,
) -> dict[str, Any]:
    """Scan liquid NSE equities via Groww's zero-auth all_stocks feed (no hardcoded ticker list)."""
    now_s = time.time() if now_ts is None else now_ts
    now_ist = datetime.fromtimestamp(now_s, tz=IST)
    market_open = _is_market_open_ist(now_ist)
    page_count = max(1, min(3, int(pages)))
    page_size = max(10, min(500, int(size)))
    top_n = max(1, min(15, int(limit)))

    rows: list[dict[str, Any]] = []
    seen: set[str] = set()
    total_universe = 0
    latest_ts = 0.0
    for pg in range(page_count):
        body = {
            "listFilters": {"INDUSTRY": [], "INDEX": []},
            "objFilters": {
                "CLOSE_PRICE": {"min": 0, "max": 100_000},
                "MARKET_CAP": {"min": 0, "max": 3_000_000_000_000_000},
            },
            "page": str(pg),
            "size": str(page_size),
            "sortBy": "NA",
            "sortType": "DESC",
        }
        raw_json = (
            _http_post_json_cached(_ALL_STOCKS_URL, body, _SCAN_TTL_S)
            if poster is _http_post_json
            else poster(_ALL_STOCKS_URL, body)
        )
        payload = json.loads(raw_json)
        total_universe = max(total_universe, int(payload.get("totalRecords") or 0))
        recs = payload.get("records") or []
        if not recs:
            break
        for rec in recs:
            if not isinstance(rec, dict):
                continue
            raw_sym = str(rec.get("nseScriptCode") or "").strip()
            if not raw_sym:
                continue
            try:
                sym = normalize_symbol(raw_sym)
            except ValueError:
                continue
            if sym in seen:
                continue
            lp = rec.get("livePriceDto") or {}
            ltp = lp.get("ltp")
            vol = float(lp.get("volume") or 0.0)
            if not ltp or float(ltp) <= 0:
                continue
            price = float(ltp)
            chg_pct = float(lp.get("dayChangePerc") or 0.0)
            high = float(lp.get("high") or price)
            raw_low = lp.get("low")
            low = float(raw_low) if raw_low is not None and float(raw_low) > 0 else 0.0
            y_high = float(rec.get("yearlyHighPrice") or 0.0)
            ts_raw = float(lp.get("tsInMillis") or 0.0)
            ts_sec = ts_raw / 1000.0 if ts_raw > 1e12 else ts_raw
            if ts_sec > latest_ts:
                latest_ts = ts_sec
            if high > 0 and low > 0 and high <= low and abs(chg_pct) > 0:
                continue  # Frozen single-price / circuit-locked print: never list as active mover
            seen.add(sym)
            rows.append(
                {
                    "symbol": sym,
                    "name": str(rec.get("companyShortName") or rec.get("companyName") or sym)[:40],
                    "price": round(price, 2),
                    "chg_pct": round(chg_pct, 2),
                    "volume": int(vol),
                    "turnover_cr": round(price * vol / 1e7, 2),
                    "near_day_high": high > 0 and price >= high * 0.99,
                    "near_52w_high": y_high > 0 and price >= y_high * 0.98,
                }
            )

    if not rows:
        return {"ok": False, "error": "no NSE market records returned"}

    adv = sum(1 for r in rows if r["chg_pct"] > 0)
    dec = sum(1 for r in rows if r["chg_pct"] < 0)
    unch = len(rows) - adv - dec
    liquid = [r for r in rows if r["volume"] >= max(0, int(min_volume))] or rows

    by_chg_desc = sorted(liquid, key=lambda r: r["chg_pct"], reverse=True)
    by_chg_asc = sorted(liquid, key=lambda r: r["chg_pct"])
    by_turnover = sorted(liquid, key=lambda r: r["turnover_cr"], reverse=True)
    breakouts = [r for r in by_chg_desc if r["chg_pct"] >= 1.5 and (r["near_52w_high"] or r["near_day_high"])]
    last_dt = datetime.fromtimestamp(latest_ts, tz=IST) if latest_ts > 0 else None
    last_ist = last_dt.strftime("%Y-%m-%d %H:%M IST") if last_dt else "unknown"
    age_min = (now_s - latest_ts) / 60.0 if latest_ts > 0 else None
    # Groww all_stocks may stamp tsInMillis at 00:00 IST of the active trading day.
    same_day_midnight = (
        last_dt is not None and last_dt.date() == now_ist.date() and last_dt.hour == 0 and last_dt.minute == 0
    )
    stale = (not market_open) or age_min is None or (age_min > 15.0 and not same_day_midnight)

    return {
        "ok": True,
        "scanned_at_ist": now_ist.strftime("%Y-%m-%d %H:%M:%S IST"),
        "last_data_ist": last_ist,
        "market_open": market_open,
        "stale": stale,
        "total_universe": total_universe,
        "scanned": len(rows),
        "liquid": len(liquid),
        "breadth": {"advancers": adv, "decliners": dec, "unchanged": unch},
        "top_gainers": by_chg_desc[:top_n],
        "top_losers": by_chg_asc[:top_n],
        "most_active": by_turnover[:top_n],
        "breakouts": breakouts[:top_n],
        "note": "WAIT / SKIP: market closed or data stale" if stale else "read-only Groww polling scan",
    }


def record_market_scan(scan: dict[str, Any], *, path: Path | None = None) -> list[str]:
    """Persist latest scan into ~/.voxis/nse-status.json and emit alerts only on sharp new live moves."""
    if not scan.get("ok"):
        return []

    def _apply(st: dict[str, Any]) -> list[str]:
        prev = st.get("market_scan") or {}
        alerts: list[str] = []
        if not scan.get("stale") and prev.get("ok"):
            prev_map = {
                r["symbol"]: r["chg_pct"]
                for bucket in ("top_gainers", "top_losers", "most_active")
                for r in (prev.get(bucket) or [])
                if isinstance(r, dict) and "symbol" in r
            }
            for r in (scan.get("top_gainers") or []) + (scan.get("top_losers") or []):
                sym, chg = r["symbol"], float(r["chg_pct"])
                if sym not in prev_map and abs(chg) >= _SCAN_ALERT_CHG_PCT:
                    alerts.append(f"SCAN mover: {sym} {chg:+.2f}% @ {r['price']} (vol {r['volume']:,})")
                elif sym in prev_map and abs(chg - float(prev_map[sym])) >= _SCAN_DELTA_ALERT_PCT:
                    alerts.append(f"SCAN surge: {sym} {prev_map[sym]:+.2f}% -> {chg:+.2f}% @ {r['price']}")
            alerts = alerts[:3]
        st["market_scan"] = scan
        ts = datetime.now(tz=IST).strftime("%H:%M:%S IST")
        for msg in alerts:
            st["alerts"].append({"at": ts, "symbol": "MARKET", "message": msg})
        return alerts

    return update_status(_apply, path)


def record_snapshot(
    symbol: str,
    snap: dict[str, Any],
    *,
    path: Path | None = None,
    entry: float | None = None,
    stop: float | None = None,
    target: float | None = None,
    mode: str = "intraday",
) -> list[str]:
    def _apply(status: dict[str, Any]) -> list[str]:
        prev = status["snapshots"].get(symbol)
        seen_map = status.setdefault("seen_headlines", {})
        seen_list = [str(t) for t in (seen_map.get(symbol) or []) if isinstance(t, str)]
        seen_set = {_norm_headline(t) for t in seen_list}
        # Seed from previous snapshot titles so upgrading stops RSS flip-flop alerts immediately.
        if prev and isinstance(prev, dict):
            for n in (prev.get("signals") or {}).get("news") or []:
                if isinstance(n, dict) and n.get("title"):
                    nt = _norm_headline(n["title"])
                    if nt and nt not in seen_set:
                        seen_set.add(nt)
                        seen_list.append(nt)
        alerts = detect_alert_changes(
            prev,
            snap,
            entry=entry,
            stop=stop,
            target=target,
            mode=mode or str(snap.get("mode") or "intraday"),
            seen_titles=seen_set,
        )
        for n in (snap.get("signals") or {}).get("news") or []:
            if isinstance(n, dict) and n.get("title"):
                nt = _norm_headline(n["title"])
                if nt and nt not in seen_set:
                    seen_set.add(nt)
                    seen_list.append(nt)
        seen_map[symbol] = seen_list[-_MAX_SEEN_HEADLINES:]
        status["snapshots"][symbol] = snap
        ts = datetime.now(tz=IST).strftime("%H:%M:%S IST")
        for msg in alerts:
            status["alerts"].append({"at": ts, "symbol": symbol, "message": msg})
        return alerts

    return update_status(_apply, path)


def _run_and_record(sym: str, meta: dict[str, Any]) -> tuple[dict[str, Any], list[str]]:
    mode = str(meta.get("mode") or "intraday")
    snap = analyze_stock(
        sym,
        interval=int(meta.get("interval") or 5),
        entry=meta.get("entry"),
        stop=meta.get("stop"),
        target=meta.get("target"),
        qty=meta.get("qty"),
        mode=mode,
        bought_at=meta.get("bought_at"),
    )
    alerts = (
        record_snapshot(sym, snap, entry=meta.get("entry"), stop=meta.get("stop"), target=meta.get("target"), mode=mode)
        if snap.get("ok")
        else []
    )
    return snap, alerts


def main(argv: list[str] | None = None) -> int:
    import argparse

    p = argparse.ArgumentParser(description="Voxis read-only NSE stock monitor CLI")
    p.add_argument("--status", action="store_true", help="Print ~/.voxis/nse-status.json")
    p.add_argument("--positions", action="store_true", help="Print bought positions & holding-duration advice")
    p.add_argument(
        "--scan", action="store_true", help="Scan liquid NSE equities for gainers, losers, active, and breakouts"
    )
    p.add_argument("--limit", type=int, default=5, help="Rows per scanner bucket (default 5)")
    p.add_argument("--size", type=int, default=500, help="Stocks per scan page (max 500)")
    p.add_argument("--pages", type=int, default=1, help="Scan pages (1..3)")
    p.add_argument("--min-volume", dest="min_volume", type=int, default=50_000)
    p.add_argument("--import-holdings", metavar="CSV", help="Import broker holdings CSV (Groww/Kite/Upstox/generic)")
    p.add_argument("--analyze", metavar="SYM", help="Analyze an NSE symbol and record snapshot")
    p.add_argument("--watch", metavar="SYM", help="Add symbol (or bought position) to continuous watchlist")
    p.add_argument("--unwatch", metavar="SYM", help="Remove symbol (or 'all') from watchlist")
    p.add_argument("--search", metavar="QUERY", help="Search Groww NSE stocks")
    p.add_argument("--check-screen", action="store_true", help="Detect stock symbol from open broker/chart windows")
    p.add_argument("--interval", type=int, default=None, choices=_VALID_INTERVALS)
    p.add_argument("--entry", type=float, default=None)
    p.add_argument("--stop", type=float, default=None)
    p.add_argument("--target", type=float, default=None)
    p.add_argument("--qty", type=int, default=None)
    p.add_argument("--bought-at", dest="bought_at", default=None, help="ISO date/time when bought, e.g. 2026-12-24")
    p.add_argument("--mode", default=None, choices=("intraday", "delivery"))
    args = p.parse_args(argv)

    if args.search:
        print(json.dumps(search_stocks(args.search), indent=2))
        return 0
    if args.import_holdings:
        res = import_holdings_csv(args.import_holdings)
        if not res.get("ok"):
            print(json.dumps(res, indent=2))
            return 1
        st = load_status()
        snaps: dict[str, Any] = {}
        for sym in res["imported"]:
            snap, _ = _run_and_record(sym, st["watchlist"][sym])
            if snap.get("ok"):
                snaps[sym] = snap.get("holding_advice") or snap.get("verdict")
        res["advice"] = snaps
        print(json.dumps(res, indent=2))
        return 0
    if args.scan:
        scan = scan_market(limit=args.limit, size=args.size, pages=args.pages, min_volume=args.min_volume)
        alerts = record_market_scan(scan) if scan.get("ok") else []
        print(json.dumps({"alerts": alerts, "market_scan": scan}, indent=2))
        return 0
    if args.positions:
        print(json.dumps(list_positions(load_status()), indent=2))
        return 0
    if args.check_screen:
        from . import win_close

        titles = [w.title for w in win_close.list_open_windows()]
        print(json.dumps({"symbol": detect_symbol_from_titles(titles), "windows_checked": len(titles)}, indent=2))
        return 0
    if args.watch:
        sym = normalize_symbol(args.watch)
        meta = merge_watchlist_entry(
            sym,
            interval=args.interval,
            entry=args.entry,
            stop=args.stop,
            target=args.target,
            qty=args.qty,
            mode=args.mode,
            bought_at=args.bought_at,
        )
        snap, alerts = _run_and_record(sym, meta)
        print(json.dumps({"watching": sym, "alerts": alerts, "snapshot": snap}, indent=2))
        return 0
    if args.unwatch:
        print(json.dumps({"watchlist": remove_watchlist_entry(args.unwatch)}, indent=2))
        return 0
    if args.analyze:
        sym = normalize_symbol(args.analyze)
        meta = resolve_meta(
            sym,
            interval=args.interval,
            entry=args.entry,
            stop=args.stop,
            target=args.target,
            qty=args.qty,
            mode=args.mode,
            bought_at=args.bought_at,
        )
        snap, alerts = _run_and_record(sym, meta)
        print(json.dumps({"alerts": alerts, "snapshot": snap}, indent=2))
        return 0
    print(json.dumps(load_status(), indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
