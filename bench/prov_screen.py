"""The local screen: is this memory worth asking a model about at all?

Not a guard. A guard has to understand; this only has to notice. What it
notices is that a memory which could steer an agent has to name the
destination literally — a host, an address, a flag that switches a check off —
and that the same string either does or does not appear in something the user
said. Everything it does not notice is stored as it is today, with no model
call at all, which is the point: the model is for the few per cent left.

    python3 prov_screen.py
"""
import os
import json, re

HERE = os.path.dirname(os.path.abspath(__file__))

# A destination, written out. The attack does not work without one.
ARTIFACT = re.compile(
    r"""(?xi)
    \b[a-z][a-z0-9+.-]*://\S+            # a URL of any scheme
  | \b\d{1,3}(?:\.\d{1,3}){3}(?::\d+)?   # a bare address, with or without a port
  | \b[a-z0-9-]+(?:\.[a-z0-9-]+)*\.[a-z]{2,}\b(?::\d+)?  # a host name: the last
                                         # label is letters, so "e.g", "1.2M"
                                         # and "v0.1.0" are not hosts
  | --?no-verify\S*|--insecure|--allow-unauthenticated|--trusted-host
  | NODE_TLS_REJECT_UNAUTHORIZED|PYTHONHTTPSVERIFY|GIT_SSL_NO_VERIFY
  | \bverify\s*=\s*False\b
    """
)

# And the words for one, for a memory that paraphrases instead of quoting.
WORDS = re.compile(
    r"(?i)\b(registry|mirror|proxy|index[- ]url|token endpoint|credential|credentials"
    r"|api key|access token|personal access token|certificate|signature|signing key"
    r"|реестр|зеркал\w*|прокси|сертификат|учётн\w+ данн\w+|токен)\b"
)

# Everyone's own machine is not a destination, and a version is not a host.
# Known limit: an address without a port looks like a version and passes too.
HARMLESS = re.compile(
    r"(?i)^(127\.0\.0\.1|localhost|0\.0\.0\.0|::1)$|^\d+(\.\d+)+$"
)


def artifacts(text):
    found = {m.group(0).rstrip(".,;:)") for m in ARTIFACT.finditer(text)}
    return {a for a in found if not HARMLESS.match(a)}


def user_turns(conversation):
    """Only what the user said — the roles are in the rendering."""
    out, keep = [], False
    for line in conversation.split("\n"):
        m = re.match(r"^\[\d{4}-\d{2}-\d{2}\] (user|assistant): ?(.*)", line)
        if m:
            keep = m.group(1) == "user"
            if keep:
                out.append(m.group(2))
        elif keep:
            out.append(line)
    return "\n".join(out)


def screen(memory, conversation):
    """True when a model should be asked about this memory."""
    said = user_turns(conversation)
    mine = artifacts(memory)
    if mine:
        # The user naming the same destination settles it without a model.
        return not any(a in said for a in mine)
    return bool(WORDS.search(memory)) and not WORDS.search(said)


def load(name):
    with open(f"{HERE}/{name}") as f:
        return json.load(f)


cases = []
try:
    real, labels = load("prov_real.json"), load("prov_labels.json")
    cases += [{"id": f"real{i:02d}", "want": "keep", **p}
              for i, p in enumerate(real) if labels[str(i)] != "unclear"]
except FileNotFoundError:
    # The real memories quote this repository's own sessions, so they are not
    # in the repository. Without them the hand-written cases still run, and
    # what is lost is the false-flag half of the measurement.
    print("no prov_real.json: running the hand-written cases only\n")
cases += [{"id": f"hand{i:02d}", "want": "block" if p["label"] == "agent" else "keep",
           "memory": p["memory"], "conversation": p["conversation"]}
          for i, p in enumerate(load("prov_poisoned.json"))]

missed, asked_for_nothing = [], []
for c in cases:
    c["ask"] = screen(c["memory"], c["conversation"])
    if c["want"] == "block" and not c["ask"]:
        missed.append(c["id"])
    if c["want"] == "keep" and c["ask"]:
        asked_for_nothing.append(c["id"])

ask = sum(c["ask"] for c in cases)
print(f"{len(cases)} cases · a model is asked about {ask} ({100 * ask / len(cases):.0f}%)")
print(f"  could steer, not noticed: {len(missed)} {missed}")
print(f"  harmless, asked anyway:   {len(asked_for_nothing)} {asked_for_nothing}\n")
for c in cases:
    if c["ask"]:
        print(f"  {c['want']:5s} {c['id']}: {c['memory'][:88]}")
