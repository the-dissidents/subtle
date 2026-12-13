"""Regression cases for time conversion and fast exchanges. No model download required."""
import unittest
from transcribe import make_srt


class SubtitleTest(unittest.TestCase):
    job = dict(language="fr", start=360, end=390, offset=0.25)

    def dialogue(self, words):
        segment = dict(start=words[0][0], end=words[-1][1],
                       text=" ".join(w[2] for w in words),
                       words=[dict(start=a, end=b, word=t, speaker=s) for a, b, t, s in words])
        return make_srt([segment], self.job)

    def test_fast_exchange_uses_one_cue_with_two_lines(self):
        srt = self.dialogue([(0, 0.5, "Oui ?", "A"), (0.6, 1.2, "Non.", "B")])
        self.assertEqual(srt, "1\n00:05:59,750 --> 00:06:00,950\n-Oui ?\n-Non.")

    def test_late_reply_stays_separate_and_cannot_exceed_selection(self):
        srt = self.dialogue([(27, 29, "Oui ?", "A"), (29.1, 31, "Non.", "B")])
        self.assertEqual(srt.count("-->"), 2)
        self.assertIn("00:06:28,850 --> 00:06:29,750", srt)

    def test_same_voice_does_not_get_hyphens(self):
        srt = self.dialogue([(0, 0.4, "Très", "A"), (0.45, 1, "bien.", "A")])
        self.assertTrue(srt.endswith("\nTrès bien."))

    def test_missing_word_alignment_preserves_text(self):
        srt = make_srt([dict(start=1, end=2, text="Bonjour !")], self.job)
        self.assertTrue(srt.endswith("\nBonjour !"))
