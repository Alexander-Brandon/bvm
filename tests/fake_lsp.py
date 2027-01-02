"""A small language server for mmte's tests, speaking LSP over stdin and stdout.

It keeps its own copy of each open document by applying mmte's incremental
changes, and answers from that copy, so a test can check that mmte kept it in
step. Its first argument picks the position encoding: utf-8 or utf-16 (default).

  hover            the word under the cursor, in a code block
  diagnostics      an error on every `bad`, a warning on every `meh`, and a
                   hint from source "mirror" whose message is the server's copy
                   of the whole document; a file with `break_other` in it also
                   gets another.rs an error at `other`
  definition       the line `fn <word>` (in another.rs for the word `other`, and in
                   dep/lib.rs for `library`)
  typeDefinition   the line `struct <word>`
  implementation   every line `impl <word>`
  references       every occurrence of the word
  rename           every occurrence, through a workspace edit
  willRename       (utf-8 only) `mod <old name>` in main.rs gets the new name; for the name `never`
                   no answer comes
  resolve          (utf-8 only) gives the completion `lazy` an import
  completion       alpha, alphabet (adds an import, in two edits at one place), beta (replaces the word)
  formatting       trailing white space removed
  documentSymbol   every `struct` and `fn`; a function is inside the struct above it
  workspace/symbol the same as a flat list for every open file, by part of the name, and
                   `slow` first waits for the next two messages
  codeAction       "Add semicolon" at the end of the line
  signatureHelp    for f(a, b) while the cursor is inside the parentheses
"""

import json
import re
import sys

ENC = sys.argv[1] if len(sys.argv) > 1 else "utf-16"
# Takes a changed document only as a whole, as taplo does.
WHOLE = "whole" in sys.argv[2:]
docs = {}


def send(msg):
    msg["jsonrpc"] = "2.0"
    body = json.dumps(msg).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()


def read():
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            sys.exit(0)
        line = line.strip()
        if not line:
            if length is not None:
                break
            continue
        k, _, v = line.decode().partition(":")
        if k.lower() == "content-length":
            length = int(v)
    return json.loads(sys.stdin.buffer.read(length))


def units(s):
    return len(s.encode("utf-16-le")) // 2 if ENC == "utf-16" else len(s.encode())


def offset(text, pos):
    """String index of an LSP position."""
    lines = text.split("\n")
    line, col = pos["line"], pos["character"]
    if line >= len(lines):
        return len(text)
    start = sum(len(l) + 1 for l in lines[:line])
    l = lines[line]
    u = 0
    for i, ch in enumerate(l):
        if u >= col:
            return start + i
        u += units(ch)
    return start + len(l)


def position(text, index):
    before = text[:index]
    line = before.count("\n")
    col_text = before[before.rfind("\n") + 1:]
    return {"line": line, "character": units(col_text)}


def rng(text, a, b):
    return {"start": position(text, a), "end": position(text, b)}


def word_at(text, index):
    s = index
    while s > 0 and (text[s - 1].isalnum() or text[s - 1] == "_"):
        s -= 1
    e = index
    while e < len(text) and (text[e].isalnum() or text[e] == "_"):
        e += 1
    return text[s:e]


def publish(uri):
    text = docs[uri]
    diags = []
    for word, sev in (("bad", 1), ("meh", 2)):
        for m in re.finditer(r"\b%s\b" % word, text):
            diags.append({"range": rng(text, m.start(), m.end()), "severity": sev,
                          "message": "%s is %s" % (word, "an error" if sev == 1 else "a warning"),
                          "source": "fake", "code": "F%d" % sev})
    diags.append({"range": rng(text, 0, 0), "severity": 4, "message": text, "source": "mirror"})
    send({"method": "textDocument/publishDiagnostics", "params": {"uri": uri, "diagnostics": diags}})
    if "break_other" in text:
        send({"method": "textDocument/publishDiagnostics", "params": {"uri": other_uri(uri), "diagnostics": [
            {"range": rng("fn other() {}", 3, 8), "severity": 1, "message": "other is broken\nmore"}]}})


def other_uri(uri):
    return uri.rsplit("/", 1)[0] + "/another.rs"


def handle(msg):
    method = msg.get("method")
    p = msg.get("params") or {}
    rid = msg.get("id")
    reply = lambda result: send({"id": rid, "result": result})

    if method is None:
        # mmte's answer to a request, to the log for tests to read.
        sys.stderr.write("answer %s\n" % json.dumps(msg.get("result")))
        sys.stderr.flush()
    elif method == "initialize":
        offered = p.get("capabilities", {}).get("general", {}).get("positionEncodings", [])
        enc = ENC if ENC in offered or ENC == "utf-16" else "utf-16"
        reply({"capabilities": {
            "positionEncoding": enc,
            "textDocumentSync": {"openClose": True, "change": 1} if WHOLE else 2,
            "hoverProvider": True,
            "definitionProvider": True,
            "referencesProvider": True,
            "typeDefinitionProvider": True,
            "implementationProvider": True,
            "renameProvider": True,
            "documentSymbolProvider": ENC == "utf-16",
            "workspaceSymbolProvider": ENC == "utf-16",
            "documentFormattingProvider": True,
            "codeActionProvider": True,
            "completionProvider": {"triggerCharacters": ["."], "resolveProvider": False},
            "workspace": {"fileOperations": {"willRename": {"filters": []}}} if ENC == "utf-8" else {},
            "signatureHelpProvider": {"triggerCharacters": ["(", ","]},
        }})
    elif method == "textDocument/didOpen":
        td = p["textDocument"]
        sys.stderr.write("opened languageId %s\n" % td["languageId"])
        sys.stderr.flush()
        docs[td["uri"]] = td["text"]
        publish(td["uri"])
    elif method == "textDocument/didChange":
        uri = p["textDocument"]["uri"]
        for c in p["contentChanges"]:
            if "range" not in c:
                docs[uri] = c["text"]
                continue
            if WHOLE:
                docs[uri] = "a part, not the whole"
                continue
            t = docs[uri]
            a, b = offset(t, c["range"]["start"]), offset(t, c["range"]["end"])
            docs[uri] = t[:a] + c["text"] + t[b:]
        publish(uri)
    elif method == "textDocument/didClose":
        del docs[p["textDocument"]["uri"]]
        sys.stderr.write("closed %s\n" % p["textDocument"]["uri"].rsplit("/", 1)[1])
        sys.stderr.flush()
    elif method == "textDocument/didSave":
        # To the log, for tests to read.
        sys.stderr.write("saved %s\n" % p["textDocument"]["uri"].rsplit("/", 1)[1])
        sys.stderr.flush()
    elif method == "textDocument/hover" and ENC == "garbled":
        sys.stdout.buffer.write(b"Content-Length: 9999999999999\r\n\r\n{}")
        sys.stdout.buffer.flush()
    elif method == "textDocument/hover":
        text = docs[p["textDocument"]["uri"]]
        word = word_at(text, offset(text, p["position"]))
        reply({"contents": {"kind": "markdown", "value": "```rust\nfn %s()\n```\n\nDocs for *%s*." % (word, word)}})
    elif method in ("textDocument/definition", "textDocument/references", "textDocument/rename"):
        uri = p["textDocument"]["uri"]
        text = docs[uri]
        word = word_at(text, offset(text, p["position"]))
        if method == "textDocument/definition":
            if word == "library":
                reply({"uri": uri.rsplit("/", 1)[0] + "/dep/lib.rs", "range": rng("fn library() {}", 3, 10)})
                return
            if word == "other":
                reply({"uri": other_uri(uri), "range": rng("fn other() {}", 3, 8)})
                return
            m = re.search(r"^fn %s\b" % re.escape(word), text, re.M)
            reply([] if not m else [{"targetUri": uri, "targetRange": rng(text, m.start(), m.end()),
                                     "targetSelectionRange": rng(text, m.start() + 3, m.end())}])
            return
        hits = [m for m in re.finditer(r"\b%s\b" % re.escape(word), text)] if word else []
        if method == "textDocument/references":
            reply([{"uri": uri, "range": rng(text, m.start(), m.end())} for m in hits])
        else:
            edits = [{"range": rng(text, m.start(), m.end()), "newText": p["newName"]} for m in hits]
            reply({"changes": {uri: edits}})
    elif method in ("textDocument/typeDefinition", "textDocument/implementation"):
        uri = p["textDocument"]["uri"]
        text = docs[uri]
        word = word_at(text, offset(text, p["position"]))
        kw = "struct" if method.endswith("typeDefinition") else "impl"
        reply([{"uri": uri, "range": rng(text, m.start(1), m.end(1))}
               for m in re.finditer(r"^%s (%s)\b" % (kw, re.escape(word)), text, re.M)])
    elif method == "textDocument/documentSymbol":
        text = docs[p["textDocument"]["uri"]]
        out = []
        for m in re.finditer(r"^\s*(struct|fn) (\w+)", text, re.M):
            s = {"name": m.group(2), "kind": 23 if m.group(1) == "struct" else 12,
                 "range": rng(text, m.start(), m.end()), "selectionRange": rng(text, m.start(2), m.end(2))}
            if m.group(1) == "fn" and out:
                out[-1].setdefault("children", []).append(s)
            else:
                out.append(s)
        reply(out)
    elif method == "workspace/symbol":
        if p["query"] == "slow":
            # Answered late, after its cancelling and the next query.
            handle(read())
            handle(read())
        reply([{"name": m.group(1), "kind": 12, "location": {"uri": uri, "range": rng(text, m.start(1), m.end(1))}}
               for uri, text in docs.items() for m in re.finditer(r"^\s*fn (\w+)", text, re.M)
               if p["query"] in m.group(1) or p["query"] == "slow"])
    elif method == "textDocument/completion":
        uri = p["textDocument"]["uri"]
        text = docs[uri]
        at = offset(text, p["position"])
        s = at
        while s > 0 and (text[s - 1].isalnum() or text[s - 1] == "_"):
            s -= 1
        e = at
        while e < len(text) and (text[e].isalnum() or text[e] == "_"):
            e += 1
        lazy = [{"label": "lazy", "kind": 6, "data": 7}] if ENC == "utf-8" else []
        reply({"isIncomplete": False, "items": lazy + [
            {"label": "alpha", "kind": 3, "detail": "fn alpha()", "documentation": "The first letter."},
            {"label": "alphabet", "kind": 6, "additionalTextEdits": [
                {"range": rng(text, 0, 0), "newText": "use "},
                {"range": rng(text, 0, 0), "newText": "letters;\n"}]},
            {"label": "beta", "kind": 14, "textEdit": {"range": rng(text, s, e), "newText": "beta_value"}},
        ]})
    elif method == "completionItem/resolve":
        # The text it is asked about is still the one before the item went in.
        uri, text = next((u, t) for u, t in docs.items() if u.endswith("main.rs"))
        assert "lazy" not in text and p["data"] == 7, text
        at = text.index("\n") + 1 if text.startswith("//") else 0
        p["additionalTextEdits"] = [{"range": rng(text, at, at), "newText": "use lazy;\n"}]
        reply(p)
    elif method == "workspace/willRenameFiles":
        names = [p["files"][0][k].rsplit("/", 1)[1].split(".")[0] for k in ("oldUri", "newUri")]
        if names[1] == "never":
            return
        uri, text = next((u, t) for u, t in docs.items() if u.endswith("main.rs"))
        reply({"changes": {uri: [{"range": rng(text, m.start(1), m.end(1)), "newText": names[1]}
                                 for m in re.finditer(r"\bmod (%s)\b" % names[0], text)]}})
    elif method == "textDocument/formatting":
        text = docs[p["textDocument"]["uri"]]
        edits = []
        for i, line in enumerate(text.split("\n")):
            stripped = line.rstrip(" \t")
            if stripped != line:
                edits.append({"range": {"start": {"line": i, "character": units(stripped)},
                                        "end": {"line": i, "character": units(line)}}, "newText": ""})
        reply(edits)
    elif method == "textDocument/codeAction":
        uri = p["textDocument"]["uri"]
        text = docs[uri]
        line = p["range"]["start"]["line"]
        end = {"line": line, "character": units(text.split("\n")[line])}
        reply([{"title": "Add semicolon", "kind": "quickfix",
                "edit": {"changes": {uri: [{"range": {"start": end, "end": end}, "newText": ";"}]}}}])
    elif method == "textDocument/signatureHelp":
        text = docs[p["textDocument"]["uri"]]
        before = text[:offset(text, p["position"])]
        open_at = before.rfind("f(")
        if open_at < 0 or ")" in before[open_at:]:
            reply(None)
            return
        reply({"signatures": [{"label": "f(a: i32, b: i32)",
                               "parameters": [{"label": "a: i32"}, {"label": "b: i32"}]}],
               "activeSignature": 0, "activeParameter": before[open_at:].count(",")})
    elif method == "shutdown":
        reply(None)
    elif method == "exit":
        sys.exit(0)
    elif rid is not None:
        reply(None)


while True:
    handle(read())
