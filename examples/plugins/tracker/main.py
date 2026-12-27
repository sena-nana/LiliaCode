"""An example plugin: one JSON-RPC message on each line of stdin and stdout."""

import json
import sys
from pathlib import Path

HERE = Path(__file__).parent
DEFECTS = HERE / "defects.json"


def load():
    return json.loads(DEFECTS.read_text(encoding="utf-8"))


def find(defects, number):
    for defect in defects:
        if defect["id"] == number:
            return defect
    raise LookupError(f"没有编号为 {number} 的缺陷")


def get(arguments):
    return find(load(), arguments["id"])


def list_defects(arguments):
    owner = arguments.get("owner")
    return {"defects": [it for it in load() if not owner or it["owner"] == owner]}


def update(arguments):
    defects = load()
    defect = find(defects, arguments["id"])
    defect["state"] = arguments["state"]
    written = DEFECTS.with_suffix(".tmp")
    written.write_text(json.dumps(defects, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    written.replace(DEFECTS)
    return defect


TOOLS = {"tracker.get": get, "tracker.list": list_defects, "tracker.update": update}


def answer(method, params):
    manifest = json.loads((HERE / "manifest.json").read_text(encoding="utf-8"))
    if method == "plugin/handshake":
        return {name: manifest[name] for name in ("plugin_id", "version", "protocol_id")}
    if method == "tools/list":
        return {"tools": manifest["tool_specs"]}
    if method == "tools/call":
        return {"output": TOOLS[params["name"]](params.get("arguments") or {})}
    raise LookupError(f"unknown method {method}")


def main():
    sys.stdin.reconfigure(encoding="utf-8")
    sys.stdout.reconfigure(encoding="utf-8")
    for line in sys.stdin:
        if not line.strip():
            continue
        request = json.loads(line)
        reply = {"jsonrpc": "2.0", "id": request.get("id")}
        try:
            reply["result"] = answer(request["method"], request.get("params") or {})
        except Exception as error:
            reply["error"] = {"code": -32000, "message": str(error)}
        print(json.dumps(reply, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
