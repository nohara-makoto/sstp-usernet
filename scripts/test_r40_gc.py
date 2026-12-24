from r40_gc import *
import tempfile
import unittest


class Evidence(unittest.TestCase):
    def test_r409_closed(self):
        row = dict(gc="Closed", api_outcome="PeerObserved(Closed)", START=1, CLOSE_ENQUEUED=0,
                   ACK_RECEIVED=0, peer_order="PEER_NO_ACK", ws_rx="BOTH", rc=0, transfer_ok=True,
                   upload_ok=True, fifo_state="NO_DATA_OBSERVED", session_result="GC_UNRESOLVED")
        self.assertEqual(verified_result(row), "PEER_CLOSED_BEFORE_ENQUEUE")
        for k,v in (("api_outcome","Failed(Closed)"), ("ws_rx","CLIENT_ONLY"),
                    ("fifo_state","UNKNOWN"), ("ACK_RECEIVED",1), ("upload_ok",False)):
            self.assertNotEqual(verified_result({**row,k:v}), "PEER_CLOSED_BEFORE_ENQUEUE")

    def test_r409_sizes(self):
        self.assertEqual([SIZES[k] for k in "GHI"], [1<<30,2<<30,67108864])
        self.assertEqual(CASES["I"], (660,10))

    def test_fifo(self):
        event = dict(event="GC_FIFO_END", queued="0", pending="0", uncertain="0", markers="1")
        self.assertEqual(fifo_snapshot([event])["fifo_state"], "NO_DATA_OBSERVED")
        for key, status in (("queued", "QUEUED_DATA"), ("pending", "FLUSH_UNCONFIRMED"),
                            ("uncertain", "UNKNOWN")):
            self.assertEqual(fifo_snapshot([{**event, key: "1"}])["fifo_state"], status)
        self.assertEqual(fifo_snapshot([event, event])["fifo_state"], "UNKNOWN")

    def test_session(self):
        row = classify("A01", {})
        row.update(transfer_ok=True, rc=0, fifo_state="NO_DATA_OBSERVED", ws_rx="BOTH",
                   reply_wait="RX", disconnect_result="OK", server_flush="OK", server_close="OK",
                   DISCONNECT=1, WS_SEND_OK=1, WS_SINK_OK=1, WS_CLOSE_RX=1, gc="OK")
        self.assertEqual(session_result(row), "GC_AND_WS_OK")
        row.update(gc="TransportCancelled", peer_order="PEER_NO_ACK")
        self.assertEqual(session_result(row), "WS_OK_PEER_NO_ACK")
        row.update(writer_error=True)
        self.assertEqual(session_result(row), "CLOSE_INCOMPLETE_OR_ERROR")
        row.update(late_data=1)
        self.assertEqual(session_result(row), "DATA_AT_RISK")

    def test_peer_close_does_not_override_gc(self):
        peer = dict(event="GC_TRANSPORT_PEER_CLOSE", kind="ws", mono_ns="20")
        ack = dict(event="GC_ACK_RECEIVED", mono_ns="10")
        self.assertEqual(server_close([peer], "WriterTerminated")["peer_gc"],
                         "PEER_NO_ACK/WriterTerminated")
        self.assertEqual(server_close([peer, ack], "OK")["peer_order"], "ACK_BEFORE_PEER")
        ack["mono_ns"] = "30"
        self.assertEqual(server_close([peer, ack], "OK")["peer_order"], "PEER_BEFORE_ACK")
        events = [dict(event="GC_WS_FLUSH_ERR", kind="SendAfterClosing"),
                  dict(event="GC_WS_CLOSE_START"), dict(event="GC_WS_CLOSE_TIMEOUT")]
        info = server_close(events, "OK")
        self.assertEqual(info["server_flush"], "ERR_SendAfterClosing")
        self.assertEqual(info["server_close"], "TIMEOUT")

    def test_reply_wait(self):
        def trace(*events):
            lines = ["CC sid=a event=WS_BOUND revision=R40.7 mono_ns=0"]
            lines += [f"CC sid=a event={ev} mono_ns={i}" for i, ev in enumerate(events, 1)]
            return close_trace(lines, "a", [])
        for status in ("ERR", "EOF", "TIMEOUT"):
            self.assertEqual(trace("WS_WAIT_START", "WS_WAIT_" + status)["reply_wait"], status)
        self.assertEqual(trace("WS_WAIT_START")["reply_wait"], "INCOMPLETE")
        self.assertEqual(trace("WS_WAIT_START", "WS_WAIT_RX")["reply_wait"], "INVALID")
        row = trace("WS_WAIT_START", "WS_CLOSE_RX", "WS_WAIT_RX")
        self.assertEqual((row["reply_wait"], row["ws_rx"]), ("RX", "CLIENT_ONLY"))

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
