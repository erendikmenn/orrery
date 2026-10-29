"""Static HTML only. Every observation, including hostile payloads, is escaped."""

from html import escape

from ..model.canonical import dumps
from .trace_report import TraceReport


def render(report: TraceReport) -> str:
    data = report.to_json()
    rows = []
    layers = data["layers"]
    assert isinstance(layers, list)
    for layer in layers:
        assert isinstance(layer, dict)
        status = str(layer["status"])
        rows.append(
            f'<details class="{escape(status, quote=True)}"'
            + (" open" if status == "fail" else "")
            + f"><summary>{escape(str(layer['layer']))} · {escape(str(layer['title']))}"
            + f" — {escape(status.upper())}</summary>"
            + f"<p>{escape(str(layer['boundary']))} · {escape(str(layer['note']))}</p>"
            + '<div class="pair"><section><h3>Expected</h3><pre>'
            + escape(dumps(layer["expected"]))
            + "</pre></section><section><h3>Observed</h3><pre>"
            + escape(dumps(layer["observed"]))
            + "</pre></section></div>"
            + "<h3>Diff</h3><pre>"
            + escape(dumps(layer["diff"]))
            + "</pre></details>"
        )
    return """<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'">
<title>Oracle trace report</title><style>
body{font:16px system-ui,sans-serif;max-width:1100px;margin:40px auto;padding:0 20px;
color:#17202a;background:#fafafa}
h1{font-size:28px}pre{white-space:pre-wrap;overflow-wrap:anywhere;
font:13px ui-monospace,monospace;background:#eee;padding:12px}
details{background:white;margin:12px 0;padding:14px;border-left:5px solid #999}
summary{cursor:pointer;font-weight:600}
.fail{border-color:#bd2532}.pass{border-color:#167344}.spec_gap{border-color:#916e00}
.pair{display:grid;grid-template-columns:1fr 1fr;gap:16px}.pair section{min-width:0}
@media(max-width:650px){.pair{grid-template-columns:1fr}}small{color:#555}
</style><main>""" + (
        f"<h1>{escape(report.scenario)} · {escape(report.title)}</h1>"
        "<small>Offline model demonstration. Unobserved layers are explicitly unchecked.</small>"
        f"<p><strong>{escape(str(data['verdict']).upper())}</strong> · First broken boundary: "
        f"{escape(str(data['first_failing_boundary'] or 'none observed'))}</p>"
        "<h2>Input</h2><pre>" + escape(dumps(data["inputs"])) + "</pre>"
        "<h2>Layer checks</h2>"
        + "".join(rows)
        + "<h2>Output and standalone reproduction</h2><pre>"
        + escape(report.repro_command)
        + "</pre>"
        + "<h2>Explicit model policies</h2><pre>"
        + escape(dumps(report.policies))
        + "</pre>"
        + "<p>Contracts: "
        + escape(", ".join(report.spec_refs))
        + "</p></main></html>"
    )
