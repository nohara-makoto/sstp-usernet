from r40_gc import *
import tempfile
import unittest


class Evidence(unittest.TestCase):
    def test_disconnect_trace(self):
        def trace(*events):
            lines = ["WD sid=b event=START revision=R40.6"]
            lines.extend(f"WD sid=a event={e} revision=R40.6" for e in events)
            return close_trace(lines, "a", [])
        for status in ("OK", "ERR", "TIMEOUT"):
            r = trace("ARMED", "START", status)
            self.assertEqual(r["disconnect_result"], status)
            self.assertEqual(r["ws_rx"], "UNMEASURED")
        self.assertEqual(trace("ARMED", "START")["disconnect_result"], "INCOMPLETE")
        self.assertEqual(trace("ARMED", "START", "START")["disconnect_result"], "INVALID")
        self.assertFalse(trace()["disconnect_armed"])

    def test_ws_close(self):
        bound = "CC sid=a event=WS_BOUND revision=R40.5 mono_ns=1"
        server = [dict(event="GC_TRANSPORT_PEER_CLOSE", kind="ws")]
        def check(*names, peer=()):
            lines = [bound, "CC sid=b event=WS_CLOSE_RX mono_ns=2"]
            lines.extend(f"CC sid=a event={name} mono_ns={i}" for i, name in enumerate(names, 2))
            return close_trace(lines, "a", peer)
        self.assertEqual(check("WS_LAST_DROP")["explicit_close"], "DROP_NO_CALL")
        self.assertEqual(check("WS_SEND_OK")["ws_rx"], "NEITHER")
        self.assertEqual(check("WS_CLOSE_RX", peer=server)["ws_rx"], "BOTH")
        self.assertEqual(check("EIO_CLOSE_RX", peer=server)["ws_rx"], "SERVER_ONLY")
        self.assertEqual(check("WS_CLOSE_RX", peer=[dict(event="GC_TRANSPORT_PEER_CLOSE",
                                                        kind="engineio")])["ws_rx"], "CLIENT_ONLY")
        self.assertEqual(close_trace([bound], "b", server)["ws_rx"], "UNMEASURED")
        self.assertFalse(close_trace([bound, bound], "a", [])["client_bound"])

    def test_transport_is_independent(self):
        def classify_events(names):
            events = [f"GC sid=a event=GC_{name} deadline_s=10 elapsed_us=41 mono_ns={i}"
                      for i, name in enumerate(names)]
            return classify("A01", dict(events=events, header=dict(
                SIZE=str(SIZE), PAUSE="0", MODE="client", REPS="1")))
        read = "TRANSPORT_READ_ERR kind=Io io_kind=ConnectionReset os_code=104"
        for index, phase in ((0, "PRE_ACK"), (len(REQUIRED), "POST_ACK")):
            row = classify_events(REQUIRED[:index] + [read] + REQUIRED[index:])
            self.assertEqual((row["gc"], row["read_phase"], row["io_kind"], row["os_code"]),
                             ("OK", phase, "ConnectionReset", "104"))
        row = classify_events(["SESSION", read, "PUMP_SOCKET_CLOSED"])
        self.assertEqual((row["gc"], row["read_phase"]), ("PUMP_CLOSED", "NO_ACK"))
        for reason in ("TransportCancelled", "WriterTerminated", "DrainTimeout", "Closed"):
            row = classify_events(["SESSION", "START", read, "RESULT_ERR reason=" + reason])
            self.assertEqual(row["gc"], reason)
        self.assertEqual(classify_events(["SESSION", read])["gc"], "UNMEASURED")

    def test_timeout_order(self):
        def sample(names):
            return lifecycle([fields(f"event=GC_{name} mono_ns={i} sender_held=true")
                              for i, name in enumerate(names.split())], "DrainTimeout")
        early = sample("CLOSE_ENQUEUED WRITER_CANCELLED ACK_DEADLINE TIMEOUT_STATE")
        self.assertEqual(early["pre_deadline_exit"], "WRITER_CANCELLED")
        self.assertEqual(early["timeout_last_stage"], "CLOSE_ENQUEUED")
        self.assertEqual(early["sender_held"], "true")
        late = sample("BATCH_FLUSH_START ACK_DEADLINE TIMEOUT_STATE WRITER_CANCELLED")
        self.assertEqual(late["pre_deadline_exit"], "NOT_OBSERVED")
        self.assertEqual(late["timeout_last_stage"], "BATCH_FLUSH_START")
        missing = sample("WRITER_CANCELLED")
        self.assertEqual(missing["timeout_last_stage"], "UNKNOWN")
        self.assertFalse(lifecycle([{"event":"GC_SESSION"}], "OK")["clock_valid"])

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
