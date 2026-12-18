#!/usr/bin/env python3
# 本地假钉钉：模拟 accessToken、创建并投放卡片、更新卡片、Stream 网关注册和 WebSocket 推送。
# 只用于验证 vibe-loop 钉钉通道，不连真实钉钉。
# 用法：fake-dingtalk.py <端口> <日志文件>
import base64, hashlib, json, socket, struct, sys, threading, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(sys.argv[1])
LOG = sys.argv[2]
lock = threading.Lock()
clients = []  # 已连上的 Stream WebSocket
cards = {}
seq = [0]

def log(entry):
    entry["at"] = time.strftime("%H:%M:%S")
    with lock:
        with open(LOG, "a") as f:
            f.write(json.dumps(entry, ensure_ascii=False) + "\n")

def ws_send(conn, text):
    data = text.encode()
    n = len(data)
    if n < 126:
        hdr = struct.pack("!BB", 0x81, n)
    elif n < 65536:
        hdr = struct.pack("!BBH", 0x81, 126, n)
    else:
        hdr = struct.pack("!BBQ", 0x81, 127, n)
    conn.sendall(hdr + data)

def ws_recv(conn):
    def exact(k):
        b = b""
        while len(b) < k:
            c = conn.recv(k - len(b))
            if not c:
                return None
            b += c
        return b
    h = exact(2)
    if not h:
        return None
    op = h[0] & 0x0F
    masked = h[1] & 0x80
    n = h[1] & 0x7F
    if n == 126:
        n = struct.unpack("!H", exact(2))[0]
    elif n == 127:
        n = struct.unpack("!Q", exact(8))[0]
    mask = exact(4) if masked else b"\0\0\0\0"
    data = exact(n) or b""
    data = bytes(b ^ mask[i % 4] for i, b in enumerate(data))
    return op, data

def push(kind, topic, data):
    seq[0] += 1
    msg = {
        "specVersion": "1.0",
        "type": kind,
        "headers": {"topic": topic, "messageId": "fake-%d" % seq[0], "contentType": "application/json", "time": str(int(time.time() * 1000))},
        "data": json.dumps(data, ensure_ascii=False),
    }
    with lock:
        cs = list(clients)
    for c in cs:
        ws_send(c, json.dumps(msg, ensure_ascii=False))
    log({"event": "push", "topic": topic, "data": data, "clients": len(cs)})
    return len(cs)

def reader(conn):
    try:
        while True:
            r = ws_recv(conn)
            if r is None:
                break
            op, data = r
            if op == 8:
                break
            if op == 1:
                try:
                    log({"event": "ack", "body": json.loads(data.decode())})
                except Exception:
                    log({"event": "ack", "raw": data.decode(errors="replace")})
    except Exception as e:
        log({"event": "reader-error", "error": str(e)})
    finally:
        with lock:
            if conn in clients:
                clients.remove(conn)
        log({"event": "stream-closed"})

class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def body(self):
        n = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(n) if n else b""
        try:
            return json.loads(raw) if raw else {}
        except Exception:
            return {"raw": raw.decode(errors="replace")}

    def reply(self, status, obj):
        b = json.dumps(obj, ensure_ascii=False).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(b)))
        self.end_headers()
        self.wfile.write(b)

    def do_GET(self):
        if self.path.startswith("/connect") and self.headers.get("Upgrade", "").lower() == "websocket":
            key = self.headers.get("Sec-WebSocket-Key", "")
            acc = base64.b64encode(hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()).decode()
            self.send_response(101)
            self.send_header("Upgrade", "websocket")
            self.send_header("Connection", "Upgrade")
            self.send_header("Sec-WebSocket-Accept", acc)
            self.end_headers()
            self.wfile.flush()
            conn = self.connection
            with lock:
                clients.append(conn)
            log({"event": "stream-connected", "path": self.path})
            reader(conn)
            self.close_connection = True
            return
        if self.path == "/fake/cards":
            return self.reply(200, cards)
        self.reply(404, {"error": "no"})

    def do_POST(self):
        b = self.body()
        p = self.path.split("?")[0]
        if p == "/v1.0/oauth2/accessToken":
            ok = b.get("appKey") == "fake-key" and b.get("appSecret") == "fake-secret"
            log({"event": "accessToken", "ok": ok})
            if not ok:
                return self.reply(400, {"code": "invalidClientIdOrSecret", "message": "bad secret"})
            return self.reply(200, {"accessToken": "fake-token", "expireIn": 7200})
        if p == "/v1.0/gateway/connections/open":
            log({"event": "connections/open", "body": b})
            if b.get("clientId") != "fake-key" or b.get("clientSecret") != "fake-secret":
                return self.reply(401, {"code": "authFailed", "message": "bad credential"})
            return self.reply(200, {"endpoint": "ws://127.0.0.1:%d/connect" % PORT, "ticket": "t-%d" % int(time.time())})
        token = self.headers.get("x-acs-dingtalk-access-token")
        if p == "/v1.0/card/instances/createAndDeliver":
            log({"event": "createAndDeliver", "token_ok": token == "fake-token", "body": b})
            cards[b.get("outTrackId")] = b
            return self.reply(200, {"success": True, "result": {"outTrackId": b.get("outTrackId"), "deliverResults": [{"spaceType": "IM_ROBOT", "success": True}]}})
        if p == "/fake/click":
            # 模拟卡片回调：outTrackId、userId、content（字符串）
            data = {"type": "actionCallback", "outTrackId": b["outTrackId"], "corpId": "dingfake", "userId": b.get("userId", "manager001"),
                    "content": json.dumps({"cardPrivateData": b["cardPrivateData"]}, ensure_ascii=False)}
            n = push("CALLBACK", "/v1.0/card/instances/callback", data)
            return self.reply(200, {"pushed": n})
        if p == "/fake/chat":
            data = {"conversationType": "1", "senderStaffId": b.get("userId", "manager001"), "msgtype": "text", "text": {"content": b.get("text", "")}, "robotCode": "fake-key"}
            n = push("CALLBACK", "/v1.0/im/bot/messages/get", data)
            return self.reply(200, {"pushed": n})
        self.reply(404, {"error": "no " + p})

    def do_PUT(self):
        b = self.body()
        if self.path.split("?")[0] == "/v1.0/card/instances":
            log({"event": "updateCard", "token_ok": self.headers.get("x-acs-dingtalk-access-token") == "fake-token", "body": b})
            cards.setdefault(b.get("outTrackId"), {}).update({"updated": b})
            return self.reply(200, {"success": True, "result": True})
        self.reply(404, {"error": "no"})

ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
