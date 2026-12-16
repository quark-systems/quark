// Privacy: how much Quark shares (docs/configuration/telemetry.md), and the events it recorded,
// sent or not, so the person can see exactly what left the machine.
import React, { useEffect, useState } from "react";
import { api, type TelemetryEvent, type TelemetryLevel } from "../api";
import { Banner, Button, EmptyState, OptionCards } from "../ui";
import { errText } from "../util";
import { chooseTelemetry, LEVELS, limitText, loadTelemetry, useTelemetry } from "../telemetry";

export function Privacy() {
  const s = useTelemetry();
  const [events, setEvents] = useState<TelemetryEvent[] | null>(null);
  const [err, setErr] = useState<string | null>(null);

  const refresh = () => api.recentTelemetry(50).then((e) => setEvents(e.reverse()), () => setEvents([]));
  useEffect(() => { void loadTelemetry(); void refresh(); }, []);

  const choose = async (level: TelemetryLevel) => {
    setErr(null);
    try { await chooseTelemetry(level); void refresh(); }
    catch (e) { setErr(errText(e)); }
  };
  const limit = s && limitText(s);

  return (
    <>
      <div className="header"><h1>Privacy</h1></div>
      <div className="screen scroll">
        <div className="privacy" data-testid="privacy">
          <section>
            <h2>Share usage with Quark</h2>
            <p className="faint">Helps us see which features work and where people get stuck. Off until you turn it on.</p>
            {err && <div className="form-error">{err}</div>}
            {!s ? <p className="faint">This quarkd doesn't report telemetry.</p> : (
              <>
                {limit && <Banner tone="info" title="Set where quarkd runs." testid="telemetry-limit">{limit}</Banner>}
                <OptionCards name="telemetry" value={s.level} options={LEVELS} onChange={(v) => void choose(v)} />
                <p className="faint">Sent to PostHog under a random id for this install ({s.install_id || "none yet"}), not your name.</p>
              </>
            )}
          </section>
          <section>
            <div className="header-row">
              <h2>Recently recorded</h2>
              <span className="spacer" />
              <Button onClick={() => void refresh()} data-testid="telemetry-refresh">Refresh</Button>
            </div>
            {events && events.length === 0 && <EmptyState title="Nothing recorded" testid="telemetry-empty">Events appear here once you share usage.</EmptyState>}
            {events && events.length > 0 && (
              <ul className="telemetry-events" data-testid="telemetry-events">
                {events.map((e, i) => (
                  <li key={i}>
                    <span className="mono">{e.event}</span>{" "}
                    <span className="faint">{new Date(e.at).toLocaleString()} · {e.sent ? "sent" : "not sent"}</span>
                  </li>
                ))}
              </ul>
            )}
          </section>
        </div>
      </div>
    </>
  );
}
