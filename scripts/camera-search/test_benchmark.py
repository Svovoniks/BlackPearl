import unittest

from benchmark import compare, metrics, rating


class BenchmarkTests(unittest.TestCase):
    def rows(self, matches):
        cases = [{"q": "bird", "targets": {"a.mp4": [[1.5, 2], [4, 5]]}},
                 {"q": "fish", "targets": {}}]
        return compare([{"name": "test", "cases": cases, "count": 2}],
                       [{"count": 2, "queries": [{"q": "fish", "matches": []},
                                                  {"q": "bird", "matches": matches}]}])

    def test_correct_file_at_wrong_time_does_not_count(self):
        row = self.rows([["a.mp4", 2000]])[0]
        self.assertTrue(row["file_hit"])
        self.assertFalse(row["exact"])
        self.assertIsNone(row["rank"])
        self.assertIsNone(self.rows([["a.mp4", None]])[0]["rank"])
        for t in [1500, 1999, 4000, 4999]:
            self.assertEqual(rating(metrics(self.rows([["a.mp4", t]]))), 100)

    def test_false_positives_affect_score(self):
        scores = metrics(self.rows([["b.jpg", None], ["a.mp4", 1800]]))
        self.assertEqual((scores["top1"], scores["top5"], scores["empty"]), (0, 1, 1))
        self.assertEqual(rating(scores), 87.5)

    def test_duplicate_hits_or_missing_queries_are_errors(self):
        with self.assertRaises(ValueError):
            self.rows([["a.mp4", 1700], ["a.mp4", 4300]])
        with self.assertRaises(ValueError):
            compare([{"name": "test", "cases": [{"q": "cat"}]}], [{"queries": []}])


if __name__ == "__main__":
    unittest.main()
