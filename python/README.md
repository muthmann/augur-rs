# Python event client

`augur_events` publishes finite NumPy event datasets to the AugurRS loopback
listener. It accepts `x`, `y`, `p` and `t` arrays from any producer. No camera,
decoder library or plugin is required.

From the repository root:

```bash
python -m pip install ./python
```

Choose **Tools → Listen for Python Events…** in AugurRS, then:

```python
import numpy as np
import augur_events

augur_events.publish_events(
    x=np.array([10, 11], dtype=np.uint16),
    y=np.array([20, 21], dtype=np.uint16),
    p=np.array([0, 1], dtype=np.uint8),
    t=np.array([100, 200], dtype=np.uint64),
    geometry=(1280, 720),
    name="example",
)
```

Inputs may also be structured NumPy arrays (`x`, `y`, `p`/`pol`/`polarity`/`on`,
`t`/`ts`/`timestamp`, as produced by `tonic`, `faery`, `expelliarmus`, or `evt3`),
mappings, or objects exposing those fields. Pass `geometry` explicitly as
`(width, height)` or `(width, height, channels)`, or provide `sensor_size` or
`dimensions` on the input object. Supported `time_unit` values are `"us"`
(default), `"ns"`, `"ms"`, and `"s"`. Floating-point seconds are rounded to the
nearest microsecond and rejected when the scaled value is non-finite or reaches
`2**64`. Timestamps are nondecreasing; coordinates must fit the geometry. Each dataset must contain at least one event so the
viewer can open a replay. Boolean/`uint` nonzero polarities and signed polarities
`> 0` mean ON (`-1` and `0` map to OFF). Publication copies bounded chunks into
the versioned packed transport; it does not make a zero-copy claim.

Reuse a connection with `with augur_events.connect() as session:` and call
`session.publish_events(...)` for each dataset. The server advertises the maximum
batch size. Only `127.0.0.1` is accepted, with default port `57295`.

Run the client tests from this directory with `python -m pytest` after installing
the `test` optional dependencies. The wire protocol is documented in
[Python Event Ingress](../docs/features/python-event-ingress.md).
