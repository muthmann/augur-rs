"""Standalone client wire-format and validation tests; no decoder dependency."""

import io
import json
import socket
import struct
import threading
from types import SimpleNamespace

import numpy as np
import pytest

import augur_events


class FakeServer:
    def __init__(self, *, max_chunk_events=3):
        self.max_chunk_events = max_chunk_events
        self.messages = []
        self.payloads = []
        self.errors = []
        self.listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.listener.settimeout(3)
        self.listener.bind(("127.0.0.1", 0))
        self.listener.listen(1)
        self.port = self.listener.getsockname()[1]
        self.thread = threading.Thread(target=self.serve, daemon=True)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, exc_type, exc, traceback):
        self.thread.join(timeout=4)
        self.listener.close()
        assert not self.thread.is_alive(), "protocol test server did not finish"
        if self.errors and exc_type is None:
            raise self.errors[0]

    def serve(self):
        try:
            conn, _ = self.listener.accept()
            with conn:
                conn.settimeout(3)
                with conn.makefile("rb") as reader:
                    hello = self.read_json(reader)
                    self.messages.append(hello)
                    self.send(conn, {"type": "hello_ok", "protocol": 1,
                                     "max_chunk_events": self.max_chunk_events})
                    while True:
                        line = reader.readline()
                        if not line:
                            return
                        start = json.loads(line)
                        self.messages.append(start)
                        assert start["type"] == "start_events"
                        self.send(conn, {"type": "start_ok"})
                        while True:
                            message = self.read_json(reader)
                            self.messages.append(message)
                            if message["type"] == "finish_events":
                                self.send(conn, {"type": "finish_ok"})
                                break
                            assert message["type"] == "event_batch"
                            payload = reader.read(message["bytes"])
                            assert len(payload) == message["bytes"]
                            self.payloads.append(payload)
                            self.send(conn, {"type": "batch_ok", "events": message["events"]})
        except Exception as exc:
            self.errors.append(exc)

    @staticmethod
    def read_json(reader):
        return json.loads(reader.readline())

    @staticmethod
    def send(conn, message):
        conn.sendall(json.dumps(message).encode() + b"\n")


def arrays():
    return dict(x=np.array([1, 2, 3, 4, 5], dtype=np.uint16),
                y=np.array([10, 20, 30, 40, 50], dtype=np.uint16),
                p=np.array([0, 1, 0, 1, 1], dtype=np.uint8),
                t=np.array([100, 200, 300, 400, 500], dtype=np.uint64))


def test_publishes_chunked_records_without_decoder_package():
    events = SimpleNamespace(**arrays(), sensor_size=(1280, 720))
    with FakeServer() as server:
        augur_events.publish_events(events, port=server.port, name="test", chunk_events=2)
    assert [m["type"] for m in server.messages] == [
        "hello", "start_events", "event_batch", "event_batch", "event_batch", "finish_events"
    ]
    assert server.messages[0]["client"] == "augur-events-python"
    assert server.messages[1]["geometry"] == [1280, 720]
    assert server.messages[1]["event_count"] == 5
    assert [m["events"] for m in server.messages if m["type"] == "event_batch"] == [2, 2, 1]
    payload = b"".join(server.payloads)
    assert len(payload) == 5 * 14
    assert struct.unpack_from("<HHBBQ", payload, 0) == (1, 10, 0, 0, 100)
    assert struct.unpack_from("<HHBBQ", payload, 4 * 14) == (5, 50, 1, 0, 500)


def test_three_element_sensor_size_is_extracted_automatically():
    events = SimpleNamespace(**arrays(), sensor_size=(1280, 720, 2))
    with FakeServer() as server:
        augur_events.publish_events(events, port=server.port)
    assert server.messages[1]["geometry"] == [1280, 720]


def test_session_reuses_connection_and_honors_server_batch_limit():
    with FakeServer(max_chunk_events=2) as server:
        with augur_events.connect(port=server.port) as session:
            session.publish_events(arrays(), geometry=(1280, 720), chunk_events=100)
            session.publish_events(**arrays(), geometry=(1280, 720), name="second")
    assert sum(m["type"] == "hello" for m in server.messages) == 1
    assert sum(m["type"] == "finish_events" for m in server.messages) == 2
    assert [m["events"] for m in server.messages if m["type"] == "event_batch"] == [2, 2, 1] * 2


def test_empty_dataset_is_rejected_before_connection():
    empty = {k: v[:0] for k, v in arrays().items()}
    with pytest.raises(ValueError, match="empty event dataset"):
        augur_events.publish_events(**empty, geometry=(1280, 720), port=1)


@pytest.mark.parametrize("field,value,message", [
    ("x", np.ones(5, dtype=np.float32), "integer array"),
    ("y", np.array([1, 2], dtype=np.uint16), "length"),
    ("t", np.array([1, 2, 0, 3, 4], dtype=np.uint64), "nondecreasing"),
    ("t", np.array([-1, 1, 2, 3, 4], dtype=np.int64), "below"),
    ("x", np.array([1280, 0, 0, 0, 0], dtype=np.uint16), "outside geometry"),
])
def test_validation_precedes_connection(field, value, message):
    values = arrays()
    values[field] = value
    with pytest.raises((TypeError, ValueError), match=message):
        augur_events.publish_events(**values, geometry=(1280, 720), port=1)


def test_client_is_loopback_only():
    with pytest.raises(ValueError, match="loopback-only"):
        augur_events.connect(host="192.0.2.1")


def test_binary_write_uses_sendall():
    sent = []
    session = object.__new__(augur_events.AugurSession)
    session._file = object()
    session._socket = SimpleNamespace(sendall=sent.append)
    session._write(memoryview(b"payload"))
    assert bytes(sent[0]) == b"payload"
    session._file = None
    with pytest.raises(augur_events.AugurProtocolError, match="closed"):
        session._write(b"after close")


def test_failed_handshake_closes_socket_and_reader(monkeypatch):
    reader = io.BytesIO(b'{"type":"error","message":"refused"}\n')
    closed = []
    connection = SimpleNamespace(makefile=lambda *args, **kwargs: reader,
                                 sendall=lambda payload: None,
                                 close=lambda: closed.append(True))
    monkeypatch.setattr(socket, "create_connection", lambda *args, **kwargs: connection)
    with pytest.raises(augur_events.AugurProtocolError, match="refused"):
        augur_events.connect()
    assert reader.closed
    assert closed == [True]


@pytest.mark.parametrize("message", [b"[]\n", b"invalid\n", b""])
def test_invalid_server_envelopes_are_reported(message):
    with pytest.raises(augur_events.AugurProtocolError):
        augur_events._read_json_line(io.BytesIO(message))


def test_structured_numpy_array_with_signed_polarity_and_aliases():
    dtype = np.dtype([("t", "<u8"), ("x", "<u2"), ("y", "<u2"), ("on", "i1")])
    structured = np.array(
        [(100, 1, 2, -1), (200, 3, 4, 0), (300, 5, 6, 1)],
        dtype=dtype,
    )
    with FakeServer() as server:
        augur_events.publish_events(structured, geometry=(346, 260, 2), port=server.port)
    assert server.messages[1]["geometry"] == [346, 260]
    payload = b"".join(server.payloads)
    assert struct.unpack_from("<HHBBQ", payload, 0) == (1, 2, 0, 0, 100)
    assert struct.unpack_from("<HHBBQ", payload, 14) == (3, 4, 0, 0, 200)
    assert struct.unpack_from("<HHBBQ", payload, 28) == (5, 6, 1, 0, 300)


def test_faery_dimensions_and_time_unit_conversions():
    container = SimpleNamespace(
        x=np.array([10, 20], dtype=np.uint16),
        y=np.array([15, 25], dtype=np.uint16),
        pol=np.array([-1, 1], dtype=np.int8),
        ts=np.array([1_500_000, 2_500_000], dtype=np.int64),
        dimensions=(640, 480),
    )
    with FakeServer() as server:
        augur_events.publish_events(container, port=server.port, time_unit="ns")
    assert server.messages[1]["geometry"] == [640, 480]
    payload = b"".join(server.payloads)
    assert struct.unpack_from("<HHBBQ", payload, 0) == (10, 15, 0, 0, 1_500)
    assert struct.unpack_from("<HHBBQ", payload, 14) == (20, 25, 1, 0, 2_500)

    with FakeServer() as server:
        augur_events.publish_events(
            x=np.array([1, 2], dtype=np.uint16),
            y=np.array([3, 4], dtype=np.uint16),
            p=np.array([False, True], dtype=bool),
            t=np.array([0.001, 0.0025], dtype=np.float64),
            geometry=(100, 100),
            time_unit="s",
            port=server.port,
        )
    payload = b"".join(server.payloads)
    assert struct.unpack_from("<HHBBQ", payload, 0) == (1, 3, 0, 0, 1_000)
    assert struct.unpack_from("<HHBBQ", payload, 14) == (2, 4, 1, 0, 2_500)

    with pytest.raises(ValueError, match="unsupported time_unit"):
        augur_events.publish_events(**arrays(), geometry=(1280, 720), time_unit="minutes", port=1)


@pytest.mark.filterwarnings("error")
def test_float_seconds_uint64_boundary_rejects_at_and_above_limit():
    at_limit_seconds = 2.0**64 / 1_000_000.0
    below_seconds = np.nextafter(at_limit_seconds, 0.0)
    above_limit_seconds = np.nextafter(at_limit_seconds, np.inf)

    converted = augur_events._convert_timestamps_to_us(
        np.array([below_seconds]), time_unit="s", validate=True
    )
    assert converted.dtype == np.uint64
    assert int(converted[0]) == 2**64 - 4_096

    for seconds in (at_limit_seconds, above_limit_seconds):
        with pytest.raises(ValueError, match="overflows uint64"):
            augur_events._convert_timestamps_to_us(
                np.array([seconds]), time_unit="s", validate=True
            )


@pytest.mark.filterwarnings("error")
@pytest.mark.parametrize("seconds", [np.nan, np.inf, -np.inf, np.finfo(np.float64).max])
def test_float_seconds_rejects_nonfinite_scaled_values(seconds):
    with pytest.raises(ValueError, match="non-finite|overflows uint64"):
        augur_events._convert_timestamps_to_us(
            np.array([seconds]), time_unit="s", validate=True
        )
