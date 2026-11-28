# SPDX-License-Identifier: Apache-2.0
"""machine-manager's cleaning and masking of text an agent can make, for every output and file (design C-17, C-20 to
C-23). Pure functions; every writer goes through them.

Values an agent can choose (file, folder and ticket names, call labels, paths below agent folders, text read from such
files) reach alert keys and texts, `mm cleanup` and `mm place`. In any output they show only cleaned: each character
of the Unicode categories in BAD_CATEGORIES (C0 and C1 controls, DEL, the bidi and other format characters, LINE and
PARAGRAPH SEPARATOR) and each `|` (the alert line's ` | do: ` separator) shows as CONTROL_STAND_IN. In plain output and
in an alert's free text such a value shows JSON-quoted unless every character is one of BARE's. machine-manager's own
commands keep their `|`; a command that holds a BAD_CATEGORIES character, or that would have named an agent value
cleaning changes, is withheld.
Every regular expression over such text runs on bounded pieces (C-22): the text is split at its line feeds (the only
record end machine-manager's files and parsers know; any other line-breaking character stays inside its line, where
the writers clean it) and each line is cut to TEXT_LINE_MAX characters, with CUT_MARK, first (lines() and cut()).
Each file machine-manager writes holds such text only cleaned (C-23): its own logs (append_line), the evidence
bundle's copies (log_text) and JSON strings (clean_obj). mask() replaces secret-shaped parts; an agent value is
masked before it is quoted, and a text made of own words and quoted values is masked part by part (mask_keep_quotes),
so a mask never takes a closing quote.
"""
import bisect
import json
import math
import re
import shlex
import unicodedata

BAD_CATEGORIES = frozenset(("Cc", "Cf", "Zl", "Zp"))
CONTROL_STAND_IN = "?"  # what is shown in place of each of them (plain ASCII, safe on every terminal)
# The characters a plain `key=value` value (and an id in an alert line's head) may hold bare; anything else, or an
# empty value, is shown JSON-quoted (C-20 (2)).
BARE = re.compile(r"[A-Za-z0-9._/:@+,~-]+")
# The stored command of an alert whose command would have named an agent value that cleaning changes (C-20 (3)):
# never run or shown; outputs show `mm explain KEY` in a line, or command=withheld.
WITHHELD_COMMAND = "(withheld)"

# The longest line any pattern sees (C-22; the profile's text_line_max, set by set_text_line_max at its load): a longer
# line is cut to this many characters and ends with CUT_MARK.
TEXT_LINE_MAX_DEFAULT = 4096
TEXT_LINE_MAX = TEXT_LINE_MAX_DEFAULT
CUT_MARK = "[...cut]"


def set_text_line_max(n):
    """Use n as TEXT_LINE_MAX (the profile's text_line_max)."""
    global TEXT_LINE_MAX
    TEXT_LINE_MAX = int(n)


def cut(line):
    """One line as a pattern may see it: at most TEXT_LINE_MAX characters; a longer line keeps its start and ends with
    CUT_MARK (so a cut line is never cut again)."""
    return line if len(line) <= TEXT_LINE_MAX else line[:TEXT_LINE_MAX - len(CUT_MARK)] + CUT_MARK


def bounded(text, limit):
    """A text for mask(): at most limit characters, and fewer than TEXT_LINE_MAX - len(CUT_MARK), so mask()'s own
    cut (cut) never splits a token. A longer text loses its last, possibly split, word: a secret cut short could
    escape the mask and show once masking shortens the text. With no white space before the cut, the whole unfinished
    word goes and CUT_MARK stands in its place (phone notifications, NOTIFY.md)."""
    work = max(1, min(limit, TEXT_LINE_MAX - len(CUT_MARK)))
    if len(text) <= work:
        return text
    head = text[:work]
    if not text[work].isspace():
        i = len(head)
        while i and not head[i - 1].isspace():
            i -= 1
        head = head[:i - 1] if i else CUT_MARK
    return head


def split_lines(text):
    """The records of a text: split at its line feeds only (C-22), as str.splitlines() would give them but for the
    other line-breaking characters (an agent can put them inside a record)."""
    parts = text.split("\n")
    if parts[-1] == "":
        parts.pop()
    return parts


def lines(text):
    """(line, line end) for each line of text split at its line feeds, the line cut (cut); the end is "\n", or "" for
    the last line."""
    pieces = text.split("\n")
    for i, piece in enumerate(pieces):
        if i == len(pieces) - 1 and not piece:
            return  # the text ended with a line feed
        yield cut(piece), "\n" if i < len(pieces) - 1 else ""


def search(rx, text):
    """The first match of rx (a pattern or its text) in one line of text, each line cut (C-22); None when none."""
    rx = re.compile(rx) if isinstance(rx, str) else rx
    for body, _ in lines(text or ""):
        m = rx.search(body)
        if m:
            return m
    return None


def too_long(text):
    """True when a line of text is longer than TEXT_LINE_MAX (search sees only its cut start)."""
    return any(len(line) > TEXT_LINE_MAX for line in (text or "").split("\n"))


def log_text(text, keep=""):
    """A copied text (an agent-writable log) for a file of machine-manager's: split at its line feeds, each line cut
    (cut) and cleaned (clean: C-17's replacement), so every reader sees the same records (C-23). keep: characters
    that stay (a tab-separated log's tab, C-23a)."""
    return "\n".join(clean(cut(line), keep) for line in text.split("\n"))


def has_controls(text):
    """text holds a BAD_CATEGORIES character (a command that does is withheld)."""
    return not text.isprintable() and any(unicodedata.category(c) in BAD_CATEGORIES for c in text)


def clean(text, keep=""):
    """An agent value as outputs show it: each BAD_CATEGORIES character and each `|` as CONTROL_STAND_IN (but the
    characters in keep)."""
    text = str(text)
    if text.isprintable() and "|" not in text:  # no control, format or separator character, no `|`
        return text
    return "".join(c if c in keep else CONTROL_STAND_IN if c == "|" or unicodedata.category(c) in BAD_CATEGORIES
                   else c for c in text)


def clean_obj(o):
    """clean() over every string inside lists and dicts (keys too)."""
    if isinstance(o, str):
        return clean(o)
    if isinstance(o, (list, tuple)):
        return [clean_obj(x) for x in o]
    if isinstance(o, dict):
        return {clean_obj(k) if isinstance(k, str) else k: clean_obj(v) for k, v in o.items()}
    return o


def quoted(value):
    """An agent value inside plain output or an alert's free text: cleaned and masked (before it is quoted, R5C-4), and
    JSON-quoted unless every character is one of BARE's (C-20 (2)), so it never reads as words of machine-manager's
    own."""
    v = mask(clean(value))
    return v if BARE.fullmatch(v) else json.dumps(v)


WORD_SHOWN_MAX = 80  # the most characters a caller's word shows with in a usage error, its quotes and `...` included
WORDS_SHOWN_MAX = 5  # the most caller words a usage error shows; then `and N more`
_WORD_SEP = "\x1f"  # between the words while they are masked: white space to every rule, and no rule's value holds it


def shown_word(value):
    """One cleaned word as quoted() shows it, cut to WORD_SHOWN_MAX characters with `...` (the quotes included)."""
    q = quoted(value)
    k = min(len(value), WORD_SHOWN_MAX - 3)
    while len(q) > WORD_SHOWN_MAX and k > 0:
        q, k = quoted(value[:k] + "..."), k - 1
    return q if len(q) <= WORD_SHOWN_MAX else "..."


def spaced(text):
    """text as the masking step of a usage error sees it: each character clean() would replace as a space, so a
    secret's name and its value stay apart by white space only, also across a line break (no new rule)."""
    if text.isprintable() and "|" not in text:
        return text
    return "".join(" " if c == "|" or unicodedata.category(c) in BAD_CATEGORIES else c for c in text)


def open_value(cuts):
    """The first of the words (spaced and bounded) in which the value of a secret's name opens with a quote that the
    words do not close: mask()'s rules for KEY=value pairs and --token style flags, each name tried, also one inside
    another value (no new rule). None when there is none. Searches can repeat over at most five bounded words."""
    text, first = _WORD_SEP.join(cuts), None
    for rule, group in ((_SECRET_RES[0], 3), (_SECRET_RES[1], 2)):
        m = rule.search(text)
        while m:
            a = m.start(group)
            if text[a] in "\"'" and text.find(text[a], a + 1) < 0:
                at = text.count(_WORD_SEP, 0, a)
                first = at if first is None else min(first, at)
                break
            m = rule.search(text, m.start() + 1)
    return first


def quoted_flags(cuts):
    """(first, last) word of each value of a --token style flag (mask()'s rule for them, no new rule) that opens with
    a quote and closes after the rule's own end (white space, also the one between two words): mask() takes the value
    only up to there, so the caller shows these words as masked. A value the KEY=value rule already takes whole (it
    runs first) is left to it, unless the words hold a private key block (mask() then masks the parts apart).
    Searches can repeat over at most five bounded words."""
    text = _WORD_SEP.join(cuts)
    taken = [] if _KEY_BEGIN.search(text) else [m.span(3) for m in _SECRET_RES[0].finditer(text)]
    starts, spans = [a for a, _ in taken], []
    m = _SECRET_RES[1].search(text)
    while m:
        a = m.start(2)
        z = text.find(text[a], a + 1) if text[a] in "\"'" else -1
        i = bisect.bisect_right(starts, a) - 1  # the last value of the KEY=value rule starting at or before a
        if z >= m.end(2) and not (i >= 0 and z < taken[i][1]):
            spans.append((text.count(_WORD_SEP, 0, a), text.count(_WORD_SEP, 0, z)))
        m = _SECRET_RES[1].search(text, a)  # no flag starts inside its own name: go on from the value's start
    return spans


def masked_words(head, spaced_head, cuts):
    """The words masked on their joined text (mask first, then clean, then mask again on the shown characters). A word
    the mask leaves as it was keeps its own characters."""
    parts = mask(_WORD_SEP.join(cuts)).split(_WORD_SEP)
    if len(parts) == len(head):  # each part is its word's: an unmasked one keeps its own characters
        parts = [w[:len(c)] if p == c and s.startswith(c) else p for w, s, c, p in zip(head, spaced_head, cuts, parts)]
    return mask(_WORD_SEP.join(clean(p) for p in parts)).split(_WORD_SEP)  # again, on the shown characters


def shown_parts(head, spaced_head, cuts):
    """Mask one run of consecutive visible words."""
    n = len(head)
    while True:  # the words before an open value are masked alone, so their own open values count too
        at = open_value(cuts[:n])
        if at is not None:
            n = at
            continue
        spans = quoted_flags(cuts[:n])
        parts = masked_words(head[:n], spaced_head[:n], cuts[:n]) if n else []
        if n == len(head) and len(parts) < n and not spans:
            at = open_value(cuts[:n - 1])  # a collapse at the end still needs the selected positions
            if at is not None:
                n = at
                continue
        if not spans or len(parts) == n:  # each part is its word's
            break
        n = min(a for a, _ in spans)  # n goes down each time: at most WORDS_SHOWN_MAX more rounds
    hide = {k for a, b in spans for k in range(a, b + 1)}
    parts = ["***" if k in hide else p for k, p in enumerate(parts)]
    return parts + ["***"] * (len(head) - n)


def usage_values(text, offset):
    """Starts of names and values from mask()'s rules, with the value starting in the current word."""
    for rule, group in ((_SECRET_RES[0], 3), (_SECRET_RES[1], 2), (_SECRET_RES[2], 3)):
        m = rule.search(text)
        while m:
            if m.start(group) >= offset:
                yield m.start(), m.start(group)
            m = rule.search(text, m.start() + 1)


def usage_key(text, opened, position):
    """The position where a private key block still open after this word began, or None."""
    end = _KEY_END.search(text) if opened is not None else None
    if opened is not None and end is None:
        return opened
    begin = _KEY_BEGIN.search(text, end.end() if end else 0)
    while begin:
        end = _KEY_END.search(text, begin.end())
        if end is None:
            return position
        begin = _KEY_BEGIN.search(text, end.end())
    return None


def usage_context(words, positions, limit):
    """Yield selected positions and their bounded text, or None when earlier words require a full mask."""
    selected = set(positions)
    tail, quotes, key, run_start = [], {}, None, 0
    for i in range(positions[-1] + 1):
        w = str(words[i])
        head = w[:limit]
        spaced_word = spaced(head)
        cut_word = len(w) > limit
        body = spaced_word
        # Only the boundary character's normalized separator status can keep the last token.
        if cut_word and not spaced(w[limit]).isspace():
            body = bounded(spaced_word + "x", limit)
        if i not in selected:
            run_start = i + 1
        hide = any(start < run_start for start in quotes.values()) or (key is not None and key < run_start)
        key = usage_key(body, key, i)
        # Only a name and separator can precede the word where a value starts. Empty words add only space.
        prefix, omitted = "", 0
        for start, prev in tail:
            prefix += prev + _WORD_SEP
            if start < run_start:
                omitted = len(prefix)
        text, offset = prefix + body, len(prefix)
        last_quotes = {q: text.rfind(q, offset) for q in "\"'"}
        for q, z in last_quotes.items():
            if z >= offset:
                quotes.pop(q, None)
        for start, value in usage_values(text, offset):
            hide = hide or start < omitted
            q = text[value]
            if last_quotes.get(q) == value:
                quotes[q] = i
        if i in selected:
            if hide:
                run_start = i + 1  # a fully masked word also ends the visible run
            yield i, None if hide else (head, spaced_word, body)
        if cut_word:
            for pos in positions:
                if pos > i:
                    yield pos, None
            return
        if body.strip():
            tail = tail[-1:] + [(i, body)]


def shown_words(words, positions=None):
    """Show up to five selected positions in their original order in a one-line E_USAGE message."""
    if positions is None:
        positions = range(len(words))
    head = positions[:WORDS_SHOWN_MAX]
    if not head:
        return ""
    # Leave room for either the five visible words or the current word and two context words.
    limit = max(1, min(600, (TEXT_LINE_MAX - len(CUT_MARK)) // max(3, len(head)) - 1))
    parts, run, previous = [], [], -2
    for i, word in usage_context(words, head, limit):
        if run and (word is None or i != previous + 1):
            parts.extend(shown_parts(*zip(*run)))
            run = []
        if word is None:
            parts.append("***")
        else:
            run.append(word)
        previous = i
    if run:
        parts.extend(shown_parts(*zip(*run)))
    shown = [shown_word(p) for p in parts]
    more = len(positions) - len(head)
    return " ".join(shown + (["and %d more" % more] if more > 0 else []))


def command_with(template, *values):
    """machine-manager's command `template % values`, each value shell-quoted; WITHHELD_COMMAND when cleaning or
    masking changes any of the values (an agent value with a replaced character, C-20 (3); a secret, R5C-4)."""
    if any(clean(v) != v or mask(v) != v for v in values):
        return WITHHELD_COMMAND
    return template % tuple(shlex.quote(v) for v in values)


# --------------------------------------------------------------------------------------------- masking

_SECRET_RES = [
    re.compile(r"(?i)\b([A-Z0-9_]*(?:TOKEN|SECRET|PASSWORD|PASSWD|PASSPHRASE|API_?KEY|ACCESS_?KEY|PRIVATE_?KEY|_KEY|CREDENTIALS?|AUTH))(\s*[=:]\s*)(\"[^\"]*\"|'[^']*'|\S+)"),
    re.compile(r"(?i)(--(?:token|password|passphrase|secret|api-key|key|auth)(?:=|\s+))(\S+)"),
    re.compile(r"(?i)\b(bearer|basic|token)(\s+)([A-Za-z0-9._~+/=-]{8,})"),
    # a JWT starts a run of its characters (not after a `-` either): one try per run, so a run of `eyJ-` costs time
    # linear in it (R5C-1), on top of C-22's cut
    re.compile(r"\b(gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk-[A-Za-z0-9_-]{16,}|xox[abpr]-[A-Za-z0-9-]{10,}"
               r"|AKIA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{30,}|(?<![A-Za-z0-9_-])eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9._-]{10,})"),
    None,  # private key blocks: _KEY_BEGIN and _KEY_END, line by line in mask()
    re.compile(r"(?<![A-Za-z0-9+_=-])[A-Za-z0-9+_=-]{32,}(?![A-Za-z0-9+_=-])"),
    # a URL's password: up to its `@`, with any `/` (a base64 password) or `:` in it (C-24), after a user name that may
    # be empty (`redis://:<password>@host`, R7C-1); a try stops at the next `://`, so a run of `://a:` costs time
    # linear in it (R5C-1)
    re.compile(r"(?i)(://[^/\s:@]*:)((?:[^@\s:]|:(?!//))+)(@)"),
]
_KEY_BEGIN = re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----")
_KEY_END = re.compile(r"-----END [A-Z ]*PRIVATE KEY-----")
KEY_MARK = "***PRIVATE KEY***"

# A path, whose segments the long-random-word rule keeps (mask's doc: "Paths ... are kept"): a word that starts with
# /, ~/, ./ or ../ at the start of the text or after white space, a quote, =, (, [ or ,; it runs to white space or a
# quote. A word starting with :// (a URL) is no path: its parts stay masked as before.
_PATH_RE = re.compile(r"""(?:^|(?<=[\s"'=(\[,]))(?:~|\.\.?)?/[^\s"']*""")
# One double-quoted part of a text (a value quoted() made, or a repr): mask_keep_quotes holds it as one _HOLE while
# the rules run over the line, then masks it inside its quotes.
_QUOTED_PART = re.compile(r'"(?:[^"\\]|\\.)*"')
# A held quoted part: NUL, its number, NUL. No rule's value stops inside one (none holds white space or a rule's
# delimiter), so a rule takes a held part whole or not at all. A line that holds a NUL itself is masked as by mask().
_HOLE = "\x00%d\x00"
_HOLE_RE = re.compile("\x00([0-9]+)\x00")


def _random(w):
    """A long word that looks random: letters and digits mixed, high entropy (hex digests and UUIDs stay)."""
    if not (re.search(r"[0-9]", w) and re.search(r"[A-Za-z]", w)) or re.fullmatch(r"[0-9a-fA-F-]+", w):
        return False
    n = len(w)
    ent = -sum(c / n * math.log2(c / n) for c in (w.count(ch) for ch in set(w)))
    return ent >= 4.2


def _mask_line(t):
    """mask()'s rules on one cut line (no private key block)."""
    t = _SECRET_RES[0].sub(lambda m: m.group(1) + m.group(2) + "***", t)
    t = _SECRET_RES[1].sub(lambda m: m.group(1) + "***", t)
    t = _SECRET_RES[2].sub(lambda m: m.group(1) + m.group(2) + "***", t)
    t = _SECRET_RES[3].sub("***", t)
    t = _SECRET_RES[6].sub(lambda m: m.group(1) + "***" + m.group(3), t)
    paths = [m.span() for m in _PATH_RE.finditer(t)]  # in text order, never overlapping
    starts = [a for a, _ in paths]

    def word(m):
        i = bisect.bisect_right(starts, m.start()) - 1  # the last path starting at or before the word (C-21: no scan)
        if i >= 0 and m.end() <= paths[i][1]:
            return m.group(0)  # a segment of a path
        return "***" if _random(m.group(0)) else m.group(0)
    return _SECRET_RES[5].sub(word, t)


def _mask_line_keep_quotes(t):
    """_mask_line() with each quoted part held whole (_HOLE): a rule that takes a value takes its whole quoted part,
    quotes and all; each part left is masked inside its quotes. So no rule ever takes one quote of a pair."""
    if "\x00" in t:
        return _mask_line(t)
    held, parts, pos = [], [], 0
    while True:  # each quote tried once (C-21): when one finds no closing quote, no later one does (escapes line up)
        i = t.find('"', pos)
        m = _QUOTED_PART.match(t, i) if i >= 0 else None
        if not m:
            break
        held.append(m.group(0)[1:-1])
        parts += [t[pos:i], _HOLE % (len(held) - 1)]
        pos = m.end()
    t = _mask_line("".join(parts) + t[pos:])
    return _HOLE_RE.sub(lambda m: '"' + _mask_line(held[int(m.group(1))]) + '"', t)


def mask(text, one_line=_mask_line):
    """Secret-shaped parts of a text replaced by ***: KEY=value pairs with secret names, --token style flags, bearer
    strings, known token prefixes, private key blocks (from BEGIN to END, as KEY_MARK), passwords in URLs and long
    random words (32+ chars, letters and digits, high entropy). Paths (_PATH_RE: the long-random-word rule never cuts
    into one), hex digests and UUIDs are kept. The rules run line by line on cut lines (C-22): a line longer than
    TEXT_LINE_MAX keeps its first TEXT_LINE_MAX characters and CUT_MARK. one_line: the rules for one line's text."""
    if not isinstance(text, str) or not text:
        return text
    out, in_key = [], False
    for body, end in lines(text):
        if in_key:  # inside a private key block: dropped up to its END
            m = _KEY_END.search(body)
            if not m:
                continue
            in_key, body = False, body[m.end():]
            out.append(one_line(body) + end)
            continue
        b = _KEY_BEGIN.search(body)
        if b:
            e = _KEY_END.search(body, b.end())
            if e is None:
                out.append(one_line(body[:b.start()]) + KEY_MARK)
                in_key = True
                continue
            out.append(one_line(body[:b.start()]) + KEY_MARK + one_line(body[e.end():]) + end)
            continue
        out.append(one_line(body) + end)
    return "".join(out)


def mask_keep_quotes(text):
    """mask() of a text that holds quoted values (alert texts, log lines, copies): it masks what mask() masks, and a
    rule takes a quoted part whole or not at all, so a closing quote never goes and a later value never shows
    unquoted (R5C-4). Each quoted part left is masked inside its quotes."""
    return mask(text, _mask_line_keep_quotes)


def mask_obj(o):
    """mask_keep_quotes() over every string inside lists and dicts (keys too)."""
    if isinstance(o, str):
        return mask_keep_quotes(o)
    if isinstance(o, list):
        return [mask_obj(x) for x in o]
    if isinstance(o, tuple):
        return tuple(mask_obj(x) for x in o)
    if isinstance(o, dict):
        return {mask_obj(k) if isinstance(k, str) else k: mask_obj(v) for k, v in o.items()}
    return o
