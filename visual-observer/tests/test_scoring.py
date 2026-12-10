"""Unit tests for observer goal scoring and actionable dedupe."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from observer.scoring import (
    dedupe_actionable,
    goal_tokens,
    is_ambiguous,
    rank_candidates,
    score_element,
)


def element(element_id: str, text: str, source: str = "uia") -> dict:
    return {"element_id": element_id, "text": text, "source": source}


class ScoringTests(unittest.TestCase):
    def test_goal_tokens_drop_verbs_and_stopwords(self):
        self.assertEqual(goal_tokens("click the Save button"), ["save", "button"])
        # Filtering everything falls back to raw tokens so a goal still matches.
        self.assertEqual(goal_tokens("press enter please"), ["press", "enter", "please"])
        self.assertEqual(goal_tokens("Submit"), ["submit"])

    def test_phrase_beats_scattered_tokens(self):
        ranked = rank_candidates(
            goal_tokens("save document"),
            [
                element("uia:Button:scattered", "Document folder, save later"),
                element("uia:Button:phrase", "Save document"),
            ],
        )
        self.assertEqual(ranked[0][1]["element_id"], "uia:Button:phrase")
        self.assertGreater(ranked[0][0], ranked[1][0])

    def test_whole_word_beats_substring(self):
        whole = score_element(["cat"], "", element("e1", "Cat"))
        substring = score_element(["cat"], "", element("e2", "Catalog"))
        self.assertGreater(whole, substring)

    def test_label_beats_id(self):
        label = score_element(["save"], "", element("e1", "Save"))
        by_id = score_element(["save"], "", element("save_btn", "Settings"))
        self.assertGreater(label, by_id)

    def test_unmatched_elements_are_excluded(self):
        ranked = rank_candidates(["zzz"], [element("e1", "Save")])
        self.assertEqual(ranked, [])

    def test_ambiguity_detected_on_close_scores(self):
        tied = rank_candidates(
            ["save"], [element("e1", "Save"), element("e2", "Save")]
        )
        self.assertTrue(is_ambiguous(tied))
        clear = rank_candidates(
            ["save", "document"],
            [element("e1", "Save document"), element("e2", "Document")],
        )
        self.assertFalse(is_ambiguous(clear))


class DedupeTests(unittest.TestCase):
    def test_dedupe_prefers_dom_and_counts_removed(self):
        uia = {"element_id": "uia:Button:Save", "text": "Save", "source": "uia", "x": 100, "y": 50}
        dom = {"element_id": "e3", "text": "save", "source": "agent_browser_dom", "x": 102, "y": 52}
        far = {"element_id": "e4", "text": "Save", "source": "agent_browser_dom", "x": 400, "y": 300}
        items, removed = dedupe_actionable([uia, dom, far])
        self.assertEqual(removed, 1)
        self.assertEqual([i["element_id"] for i in items], ["e3", "e4"])

    def test_dedupe_keeps_empty_text_items(self):
        a = {"element_id": "e1", "text": "", "source": "uia", "x": 10, "y": 10}
        b = {"element_id": "e2", "text": "", "source": "agent_browser_dom", "x": 10, "y": 10}
        items, removed = dedupe_actionable([a, b])
        self.assertEqual(removed, 0)
        self.assertEqual(len(items), 2)


if __name__ == "__main__":
    unittest.main()
