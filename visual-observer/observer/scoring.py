"""Goal-to-element scoring for observer action planning.

Pure functions, no observer state: the service supplies already-filtered
fresh elements and this module ranks them against a goal string.

Weights (per goal token):
- whole-word match in element text: 3 (a label word is strong evidence)
- substring match in element text: 1 (e.g. token inside a longer word)
- whole-word match in element id: 1 (ids are weaker evidence than labels)
- substring match in element id: 0.25
Phrase bonus: the full token phrase appearing contiguously in the label
adds 4, in the id adds 1. A phrase match therefore beats scattered tokens.

Ambiguity: a plan is ambiguous when the runner-up scores within
AMBIGUITY_MARGIN points of the winner, so callers surface alternatives
instead of silently trusting candidates[0].
"""

from __future__ import annotations

import re
from typing import Any

# Action words carry no target information ("click the Save button").
GOAL_VERBS = {
    "click", "press", "tap", "hit", "type", "enter", "clicking", "pressing",
}
STOPWORDS = {
    "the", "a", "an", "to", "in", "on", "for", "and", "or", "of", "my",
    "me", "it", "this", "that", "please", "is", "at", "by",
}

WHOLE_WORD_TEXT = 3.0
SUBSTRING_TEXT = 1.0
WHOLE_WORD_ID = 1.0
SUBSTRING_ID = 0.25
PHRASE_TEXT = 4.0
PHRASE_ID = 1.0
AMBIGUITY_MARGIN = 1.0
CENTRE_TOLERANCE_PX = 4

_WORD_RE = re.compile(r"[a-z0-9]+")


def normalize_text(value: Any) -> str:
    """Lowercase, collapse whitespace; used for phrase and dedupe keys."""
    return " ".join(str(value or "").lower().split())


def goal_tokens(goal: str) -> list[str]:
    """Content tokens from a goal: verbs/stopwords dropped, order kept.

    Falls back to the raw (>1 char) tokens when filtering would leave
    nothing, so a goal that is only a verb (e.g. "Submit"-style single
    word goals) still matches against labels/ids.
    """
    raw = [w.lower().strip(".,:;!?\"'()[]") for w in goal.replace("_", " ").split()]
    raw = [w for w in raw if len(w) > 1]
    tokens: list[str] = []
    for word in raw:
        if word in GOAL_VERBS or word in STOPWORDS:
            continue
        if word not in tokens:
            tokens.append(word)
    return tokens or raw


def phrase_text(tokens: list[str]) -> str:
    return " ".join(tokens) if len(tokens) > 1 else ""


def _words(value: str) -> set[str]:
    return set(_WORD_RE.findall(value.lower()))


def score_element(tokens: list[str], phrase: str, element: dict) -> float:
    text = str(element.get("text") or element.get("name") or "")
    element_id = str(element.get("element_id") or element.get("id") or "")
    text_words = _words(text)
    id_words = _words(element_id)
    text_lower = text.lower()
    id_lower = element_id.lower()
    score = 0.0
    for token in tokens:
        if token in text_words:
            score += WHOLE_WORD_TEXT
        elif token in text_lower:
            score += SUBSTRING_TEXT
        if token in id_words:
            score += WHOLE_WORD_ID
        elif token in id_lower:
            score += SUBSTRING_ID
    if phrase:
        if phrase in normalize_text(text):
            score += PHRASE_TEXT
        elif phrase in normalize_text(element_id):
            score += PHRASE_ID
    return score


def rank_candidates(tokens: list[str], elements: list[dict]) -> list[tuple[float, dict]]:
    """Elements scoring > 0, best first (stable for equal scores)."""
    phrase = phrase_text(tokens)
    scored = [
        (score_element(tokens, phrase, element), element) for element in elements
    ]
    ranked = [(score, el) for score, el in scored if score > 0]
    ranked.sort(key=lambda pair: pair[0], reverse=True)
    return ranked


def is_ambiguous(ranked: list[tuple[float, dict]]) -> bool:
    if len(ranked) < 2:
        return False
    return (ranked[0][0] - ranked[1][0]) <= AMBIGUITY_MARGIN


def dedupe_actionable(items: list[dict]) -> tuple[list[dict], int]:
    """Drop UIA/DOM duplicates of the same control, preferring DOM.

    Two items are duplicates when their normalized text is non-empty and
    equal and their centres are within CENTRE_TOLERANCE_PX on both axes.
    A DOM item (`agent_browser_dom`) replaces a UIA item; otherwise the
    first item wins. Returns (kept items, duplicates removed).
    """
    kept: list[dict] = []
    removed = 0
    for item in items:
        key = normalize_text(item.get("text") or item.get("name") or "")
        duplicate_at = None
        if key:
            for index, existing in enumerate(kept):
                if normalize_text(existing.get("text") or existing.get("name") or "") != key:
                    continue
                if (
                    abs(int(item.get("x", 0)) - int(existing.get("x", 0))) <= CENTRE_TOLERANCE_PX
                    and abs(int(item.get("y", 0)) - int(existing.get("y", 0))) <= CENTRE_TOLERANCE_PX
                ):
                    duplicate_at = index
                    break
        if duplicate_at is None:
            kept.append(item)
            continue
        removed += 1
        existing = kept[duplicate_at]
        if item.get("source") == "agent_browser_dom" and existing.get("source") != "agent_browser_dom":
            kept[duplicate_at] = item
    return kept, removed
