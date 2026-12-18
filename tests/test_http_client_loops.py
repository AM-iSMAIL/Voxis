"""The pooled httpx client must not cross event loops.

`_http.client()` pools one AsyncClient per base URL for the whole process.
The CLI runs several `asyncio.run()` blocks (doctor --ping, bench --provider),
so a client created in one loop used to be handed to the next loop, where
httpx fails with "Event loop is closed" before sending anything.
"""

import asyncio
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from voxis.providers._http import _origin, aclose_all, client, post_json, sse_json


class _Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_POST(self):
        self.rfile.read(int(self.headers.get("content-length", 0)))
        body = b'{"ok": true}'
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def test_only_loopback_clients_ignore_environment():
    async def check():
        try:
            for host in ("localhost", "127.0.0.2", "[::1]"):
                origin = _origin(f"http://{host}:8080/v1/chat?model=test")
                assert origin == f"http://{host}:8080"
                assert not client(origin).trust_env
            assert client("https://localhost.example.com/v1").trust_env
        finally:
            await aclose_all()

    asyncio.run(check())


def test_loopback_skips_proxy_but_remote_still_uses_it(monkeypatch):
    class Handler(_Handler):
        def do_POST(self):
            self.rfile.read(int(self.headers.get("content-length", 0)))
            # A proxy sees an absolute URL; the origin sees just the path.
            body = b'{"proxy":true}' if self.path.startswith("http://") else b'{"proxy":false}'
            if self.path.endswith("/stream"):
                body = b"data: " + body + b"\n\n"
            self.send_response(200)
            self.send_header("content-length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        local = f"http://127.0.0.1:{server.server_port}"
        for key in ("NO_PROXY", "no_proxy"):
            monkeypatch.delenv(key, raising=False)
        monkeypatch.setenv("http_proxy", local)

        async def check():
            try:
                assert await post_json(local + "/chat", headers={}, payload={}) == {"proxy": False}
                remote = "http://model.invalid/chat"
                assert await post_json(remote, headers={}, payload={}) == {"proxy": True}
                events = sse_json(local + "/stream", headers={}, payload={}, base_url=local)
                assert [event async for event in events] == [{"proxy": False}]
            finally:
                await aclose_all()

        try:
            asyncio.run(check())
        finally:
            server.shutdown()


def test_pooled_client_is_not_reused_across_event_loops():
    server = ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
    server.daemon_threads = True
    server.block_on_close = False  # keep-alive handler threads outlive the test
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{server.server_address[1]}/v1/chat"
    try:

        async def call():
            return await post_json(url, headers={}, payload={"q": 1})

        assert asyncio.run(call()) == {"ok": True}
        # A second asyncio.run() is a new loop: reusing the first client fails.
        assert asyncio.run(call()) == {"ok": True}
    finally:
        server.shutdown()
        server.server_close()


def test_loopback_forms_that_skip_the_proxy():
    from voxis.config import _is_loopback, ws_proxy

    # IPv4-mapped IPv6 and a fully qualified "localhost." are this Mac too.
    for host in (
        "localhost",
        "LOCALHOST.",
        "localhost.",
        "127.0.0.1",
        "127.9.9.9",
        "::1",
        "[::1]",
        "::ffff:127.0.0.1",
        "[::ffff:127.0.0.1]",
    ):
        assert _is_loopback(host), host
    for host in ("", None, "localhost.example.com", "10.0.0.1", "::ffff:10.0.0.1", "8.8.8.8", "example.com."):
        assert not _is_loopback(host), host
    assert ws_proxy("wss://[::ffff:127.0.0.1]:9/v1") is None
    assert ws_proxy("wss://localhost.:9/v1") is None
    assert ws_proxy("wss://api.example/v1") is True

    # httpx clients follow the same rule: no proxy for these hosts.
    async def check():
        try:
            assert not client("http://[::ffff:127.0.0.1]:8080").trust_env
            assert not client("http://localhost.:8080").trust_env
        finally:
            await aclose_all()

    asyncio.run(check())


def test_concurrent_active_event_loops_keep_isolated_pooled_clients():
    from voxis.providers import _http

    url = "https://concurrent.example.invalid/v1"
    barrier = threading.Barrier(2)
    seen: list[tuple[int, int, object, object]] = []
    errors: list[BaseException] = []

    def worker(slot: int) -> None:
        async def run():
            c1 = client(url)
            barrier.wait(timeout=5)
            c2 = client(url)
            seen.append((slot, id(asyncio.get_running_loop()), c1, c2))
            await aclose_all()
            assert c1.is_closed

        try:
            asyncio.run(run())
        except BaseException as exc:  # pragma: no cover - surfaced below
            errors.append(exc)

    threads = [threading.Thread(target=worker, args=(i,)) for i in (0, 1)]
    for t in threads:
        t.start()
    for t in threads:
        t.join(timeout=10)

    assert not errors
    assert len(seen) == 2
    assert seen[0][2] is seen[0][3]
    assert seen[1][2] is seen[1][3]
    assert seen[0][2] is not seen[1][2]
    assert url not in _http._clients
    assert len(_http._loop_clients) == 0


def test_adapters_reuse_pooled_client_and_aclose_cleans_up(monkeypatch):
    from unittest.mock import patch

    import httpx

    from voxis.audio.stt import LocalWhisper, probe_local
    from voxis.decide.base import Question
    from voxis.decide.jev import JevDecider
    from voxis.providers import _http
    from voxis.providers.base import Message
    from voxis.providers.openai_responses import OpenAIResponses

    monkeypatch.setattr("voxis.providers._http._clients", {})

    async def check():
        created = []
        orig_async_client = httpx.AsyncClient

        class CountingServerHandler:
            def __call__(self, request: httpx.Request) -> httpx.Response:
                if request.url.path.endswith("/responses"):
                    return httpx.Response(
                        200,
                        content=b'data: {"type":"response.output_text.delta","delta":"hi"}\n\ndata: [DONE]\n\n',
                        headers={"content-type": "text/event-stream"},
                    )
                if request.url.path.endswith("/systemone"):
                    return httpx.Response(200, json={"answers": {"ok": {"type": "noul", "noul": 0.8}}})
                if request.url.path.endswith("/audio/transcriptions"):
                    return httpx.Response(200, json={"text": "hello"})
                if request.url.path.endswith("/models"):
                    return httpx.Response(200, json={"data": []})
                return httpx.Response(404)

        handler = CountingServerHandler()

        def tracking_client(**kwargs):
            c = orig_async_client(transport=httpx.MockTransport(handler), **kwargs)
            created.append((c, kwargs))
            return c

        with patch("voxis.providers._http.httpx.AsyncClient", side_effect=tracking_client):
            resp_prov = OpenAIResponses(api_key="test-key", base_url="https://api.example.invalid/v1")
            out1 = [t async for t in resp_prov.stream([Message("user", "1")])]
            out2 = [t async for t in resp_prov.stream([Message("user", "2")])]
            assert out1 == ["hi"] and out2 == ["hi"]

            jev = JevDecider(api_key="test-key", base_url="https://jev.example.invalid/v1")
            q = [Question("ok", "predicate", "ok?")]
            a1 = await jev.decide(q, text="1")
            a2 = await jev.decide(q, text="2")
            assert len(a1) == 1 and len(a2) == 1

            stt = LocalWhisper("whisper-1", "http://127.0.0.1:8178/v1")
            t1 = await stt.transcribe(b"\0\0" * 400, 16000)
            t2 = await stt.transcribe(b"\0\0" * 400, 16000)
            assert t1 == "hello" and t2 == "hello"
            # probe_local uses the loopback origin client without creating another client instance per request.
            status = await probe_local("http://127.0.0.1:8178/v1")
            assert status.startswith("answers at")

        # Exactly one pooled client per distinct base/origin (never per-request).
        assert len(created) == 4
        assert all(kw["follow_redirects"] is False for _, kw in created)
        for c, _ in created:
            assert not c.is_closed

        await aclose_all()
        for c, _ in created:
            assert c.is_closed

    asyncio.run(check())


def test_pooled_client_reuses_single_tcp_connection():
    from voxis.decide.jev import JevDecider
    from voxis.decide.base import Question

    connections = 0

    class KeepAliveHandler(_Handler):
        def setup(self):
            nonlocal connections
            connections += 1
            super().setup()

        def do_POST(self):
            self.rfile.read(int(self.headers.get("content-length", 0)))
            body = b'{"answers":{"ok":{"type":"noul","noul":0.5}}}'
            self.send_response(200)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    server = ThreadingHTTPServer(("127.0.0.1", 0), KeepAliveHandler)
    server.daemon_threads = True
    server.block_on_close = False
    threading.Thread(target=server.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{server.server_address[1]}/v1"
    try:

        async def run():
            try:
                decider = JevDecider(api_key="test-key", base_url=base)
                q = [Question("ok", "predicate", "ok?")]
                for _ in range(3):
                    res = await decider.decide(q, text="hi")
                    assert res[0].probability == 0.5
            finally:
                await aclose_all()

        asyncio.run(run())
        assert connections == 1
    finally:
        server.shutdown()
        server.server_close()
