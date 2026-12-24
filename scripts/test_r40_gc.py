from r40_gc import *
import tempfile
import unittest


class Evidence(unittest.TestCase):
    def test_denominator(self):
        sha = "a"*64
        data = dict(header=dict(SIZE=str(SIZE), PAUSE="20", MODE="client", REPS="1"),
                    rc=0, client=[f"ASYNC_BIDIR size={SIZE} got={SIZE} ok=True sha256={sha} expected_sha256={sha}"])
        def result(events):
            return classify("C01", dict(data, events=events))
        good = [f"GC sid=a event=GC_{k} deadline_s=10 elapsed_us=123" for k in REQUIRED]
        self.assertEqual(result(good)["gc"], "OK")
        self.assertEqual(result(good[::-1])["gc"], "OK")
        for i in range(len(good)):
            self.assertEqual(result(good[:i]+good[i+1:])["gc"], "UNMEASURED")
            self.assertEqual(result(good+[good[i]])["gc"], "UNMEASURED")
        self.assertEqual(result(good+["GC sid=a event=GC_ACK_ERROR"])["gc"], "EVENT_ERROR")
        self.assertEqual(result(good[:2]+["GC sid=a event=GC_OUTBOUND_TIMEOUT"])["gc"], "OUTBOUND_TIMEOUT")
        self.assertEqual(result(good[:4]+["GC sid=a event=GC_RESULT_ERR reason=Closed"])["gc"], "Closed")
        self.assertEqual(result(good+["GC sid=b event=GC_SESSION"])["gc"], "UNMEASURED")
        self.assertTrue(result([])["transfer_ok"])
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root/"C01.json").write_text(json.dumps(dict(data, events=good)))
            summarize(root, dict(cases="C", reps=12))
            s = json.loads((root/"summary.json").read_text())["C"]
            self.assertEqual((s["gc_ok"],s["gc_pct"],s["outcomes"]["UNMEASURED"]), (1,8.33,11))


if __name__ == "__main__":
    unittest.main()
