package main

// While a workspace is suspended, the router holds each request until the actor has resumed. A cold boot from S3
// takes about 40 s, and the browser, oauth2-proxy or the router gives up long before that with a bare 504 or a
// Quark "can't connect". So before proxying, the gateway checks the actor's state itself, starts the resume and answers
// at once: a browser page load gets a status page that reloads until the workspace is up, anything else (Quark's
// fetches and WebSocket reconnects) a quick 503 with Retry-After. Errors on the way show the same way.

import (
	"context"
	"errors"
	"fmt"
	"html"
	"log/slog"
	"net/http"
	"strings"
	"time"

	ateapi "go.ate.dev/substrate/api/ateapi/v1"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

// actorWaker is the part of the ATE API the gateway needs to wake a workspace (ateProvisioner).
type actorWaker interface {
	ActorState(ctx context.Context, ref actorRef) (ateapi.ActorState, error)
	Resume(ctx context.Context, ref actorRef) error
}

const (
	runningTTL  = 15 * time.Second // a RUNNING answer skips the state check for this long
	stateWait   = 5 * time.Second  // a slow ATE API falls back to the old path (the router resumes on its own)
	wakeTimeout = 3 * time.Minute  // one resume attempt; the page's next reload starts another
	wakeBackoff = 5 * time.Second  // after a failed attempt (e.g. the pool is full), before the next one
	crashNote   = 2 * time.Minute  // the keeper restarts a crashed Cluster within seconds; past this, say it crashed
	wakeRetry   = "3"              // seconds, in Retry-After and the page's refresh
)

// wake is one resume attempt: when it started, and how it ended (zero end: still running).
type wake struct {
	started, ended time.Time
	err            error
	failingSince   time.Time // when the run of failed wakes this one belongs to began; zero while none failed
	deleting       bool      // the Cluster is being deleted: never resume it
}

// errCrashed is what an open tab is told about a Cluster whose restart is waiting (keeper.go restartDelays).
var errCrashed = errors.New("it stopped unexpectedly and restarts by itself; reload to try now")

// bareUpstream: the router or Quark answered 502/503/504 with no body, which a browser shows as a blank error page.
type bareUpstream struct{ code int }

func (e *bareUpstream) Error() string {
	return fmt.Sprintf("workspace answered %d with no body", e.code)
}

// awake reports whether ref can be proxied now. When it can't, it has started a resume (one per actor at a time)
// and returns the attempt in progress, or the last one that failed. A failed state check proxies as before.
func (g *gateway) awake(ctx context.Context, ref actorRef) (bool, wake) {
	ok, _, w := g.check(ctx, ref, true)
	return ok, w
}

// check is awake with a choice: mayWake false leaves a suspended actor asleep and reports asleep instead (a Cluster's
// open tab, clusters.go), and a crashed one to the keeper. One state lookup either way.
func (g *gateway) check(ctx context.Context, ref actorRef, mayWake bool) (ok, asleep bool, w wake) {
	if g.waker == nil {
		return true, false, wake{}
	}
	now := time.Now()
	g.mu.Lock()
	until, cached := g.running[ref]
	g.mu.Unlock()
	if cached && now.Before(until) {
		return true, false, wake{}
	}
	sctx, cancel := context.WithTimeout(ctx, stateWait)
	state, err := g.waker.ActorState(sctx, ref)
	cancel()
	if err != nil {
		slog.Warn("actor state; proxying", "actor", ref.atespace+"/"+ref.name, "err", err)
		return true, false, wake{}
	}
	// A Cluster's crashed core only: read its entry before taking g.mu, so a
	// slow read stops this request, not every request. The dialer would
	// revert and resume it, which is not for a Cluster being deleted.
	var gone bool
	var goneErr error
	deletingRead := false
	if state == ateapi.ActorState_ACTOR_STATE_CRASHED && mayWake {
		if dp, ok := dataPlaneOf(ref); ok && g.deleting != nil {
			deletingRead = true
			dctx, dcancel := context.WithTimeout(ctx, stateWait)
			gone, goneErr = g.deleting(dctx, dp)
			dcancel()
		}
	}
	g.mu.Lock()
	defer g.mu.Unlock()
	switch state {
	case ateapi.ActorState_ACTOR_STATE_RUNNING:
		g.running[ref] = now.Add(runningTTL)
		delete(g.wakes, ref)
		return true, false, wake{}
	case ateapi.ActorState_ACTOR_STATE_CRASHED:
		if mayWake {
			if deletingRead {
				if goneErr != nil { // a failed read waits, as a failed wake
					w := g.wakes[ref]
					w.started, w.ended, w.err = now, now, goneErr
					g.wakes[ref] = w
					return false, false, w
				} else if gone {
					w := wake{started: now, ended: now, deleting: true}
					g.wakes[ref] = w
					return false, false, w
				}
			}
			return true, false, wake{} // the dialer reverts it to its last snapshot, then the router resumes it
		}
		// A Cluster's open tab waits for the keeper (keeper.go): its polls would restart a crashing core without end.
		// ended lets the first poll that finds it SUSPENDED resume it, should the keeper's resume have failed.
		w, seen := g.wakes[ref]
		if !seen {
			w.started = now
		}
		w.ended = now
		if now.Sub(w.started) >= crashNote {
			w.err = errCrashed
		}
		g.wakes[ref] = w
		return false, false, w
	case ateapi.ActorState_ACTOR_STATE_SUSPENDED, ateapi.ActorState_ACTOR_STATE_SUSPENDING:
		if w, done := g.wakes[ref]; done && w.deleting {
			return false, false, w // being deleted: resume() recorded it, start none
		}
		if _, waking := g.wakes[ref]; !mayWake && !waking {
			return false, true, wake{}
		}
		// None yet, or the last one failed a while ago: start one. Its error stays on the page until it ends.
		if state == ateapi.ActorState_ACTOR_STATE_SUSPENDED {
			if w, ok := g.wakes[ref]; !ok || (!w.ended.IsZero() && now.Sub(w.ended) >= wakeBackoff) {
				g.wakes[ref] = wake{started: now, err: w.err, failingSince: w.failingSince}
				go g.resume(ref)
			}
		}
	}
	// SUSPENDED, or in between (RESUMING, SUSPENDING): wait for it.
	w, found := g.wakes[ref]
	if !found {
		w = wake{started: now}
	}
	return false, false, w
}

func (g *gateway) resume(ref actorRef) {
	ctx, cancel := context.WithTimeout(context.Background(), wakeTimeout)
	defer cancel()
	start := time.Now()
	// One read per wake, not per request: a Cluster's core that is being
	// deleted is never resumed, and keepWaking never starts for it.
	if dp, ok := dataPlaneOf(ref); ok && g.deleting != nil {
		if gone, err := g.deleting(ctx, dp); err != nil {
			// A failed read is a failed wake: tried again after wakeBackoff.
			g.mu.Lock()
			since := g.wakes[ref].failingSince
			if since.IsZero() {
				since = start
			}
			g.wakes[ref] = wake{started: start, ended: time.Now(), err: err, failingSince: since}
			g.mu.Unlock()
			return
		} else if gone {
			g.mu.Lock()
			g.wakes[ref] = wake{started: start, ended: time.Now(), deleting: true}
			g.mu.Unlock()
			return
		}
	}
	err := g.waker.Resume(ctx, ref)
	g.mu.Lock()
	defer g.mu.Unlock()
	if err != nil {
		slog.Warn("wake", "actor", ref.atespace+"/"+ref.name, "err", err, "took", time.Since(start).Round(time.Millisecond))
		since := g.wakes[ref].failingSince
		if since.IsZero() {
			since = start
		}
		g.wakes[ref] = wake{started: start, ended: time.Now(), err: err, failingSince: since}
		if dp, ok := dataPlaneOf(ref); ok && g.retryWake != nil && status.Code(err) == codes.ResourceExhausted {
			go g.keepWaking(dp)
		}
		return
	}
	slog.Info("wake", "actor", ref.atespace+"/"+ref.name, "took", time.Since(start).Round(time.Millisecond))
	delete(g.wakes, ref)
	g.running[ref] = time.Now().Add(runningTTL)
}

// keepWaking hands a core that found no room to the idle controller, which tries each minute for an hour (idle.go
// wakeGiveUp): whoever asked may have closed the tab before a machine was added.
func (g *gateway) keepWaking(dp string) {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	if err := g.retryWake(ctx, dp, time.Now()); err != nil {
		slog.Warn("wake: keep trying", "dp", dp, "err", err)
	}
}

// forgetOnSuspend is the idle controller's actors: after it suspends one, the next request checks the state again
// rather than trusting a RUNNING cached a moment before (and proxying, which the router answers by resuming it).
type forgetOnSuspend struct {
	idleActors
	g *gateway
}

func (f forgetOnSuspend) Suspend(ctx context.Context, ref actorRef) error {
	err := f.idleActors.Suspend(ctx, ref)
	f.g.forgetRunning(ref)
	return err
}

// forgetRunning makes the next request re-check ref's state, after the proxy failed to reach it.
func (g *gateway) forgetRunning(ref actorRef) {
	g.mu.Lock()
	delete(g.running, ref)
	g.mu.Unlock()
}

// wantsPage: a browser page load, which can show HTML. Quark's fetches, its WebSocket and other clients get status codes.
func wantsPage(r *http.Request) bool {
	if r.Method != http.MethodGet && r.Method != http.MethodHead {
		return false
	}
	if mode := r.Header.Get("Sec-Fetch-Mode"); mode != "" {
		return mode == "navigate"
	}
	return strings.Contains(r.Header.Get("Accept"), "text/html")
}

// notReady answers a request for a workspace that isn't running yet.
func notReady(w http.ResponseWriter, r *http.Request, wk wake) {
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("Retry-After", wakeRetry)
	if !wantsPage(r) {
		http.Error(w, "workspace is starting; retry shortly", http.StatusServiceUnavailable)
		return
	}
	status := `<span class="pill creating">Starting</span>`
	note := `Restoring it from its last snapshot usually takes under a minute. Your files and agent sessions are kept.`
	if wk.err != nil {
		status = `<span class="pill failed">Retrying</span>`
		note = "The last attempt to start it failed (" + html.EscapeString(shortErr(wk.err)) +
			"). Trying again. If this keeps happening, ask an admin; the workers may be full."
	}
	statusPage(w, "Waking your workspace", "Waking up your workspace", fmt.Sprintf(
		`<p class="row">%s <span class="muted">started %s ago</span></p><p class="muted" role="status">%s This page reloads by itself and opens your workspace when it is up.</p>`,
		status, time.Since(wk.started).Round(time.Second), note))
}

// unreachable answers a request the proxy couldn't complete: the tunnel failed, timed out, or came back as a bare 5xx.
func unreachable(w http.ResponseWriter, r *http.Request, err error) {
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("Retry-After", wakeRetry)
	code := http.StatusBadGateway
	var bare *bareUpstream
	switch {
	case errors.As(err, &bare):
		code = bare.code
	case errors.Is(err, context.DeadlineExceeded):
		code = http.StatusGatewayTimeout
	}
	if !wantsPage(r) {
		http.Error(w, "workspace is not reachable right now; retry shortly", code)
		return
	}
	statusPage(w, "Workspace not reachable", "Your workspace is not answering", fmt.Sprintf(
		`<p class="row"><span class="pill failed">%d</span> <span class="muted">%s</span></p><p class="muted" role="status">It may still be starting or moving to another worker. This page tries again by itself. If it keeps failing, check the workspace on <a href="%s">settings</a>.</p>`,
		code, html.EscapeString(shortErr(err)), settingsPath))
}

// deletingPage is the final answer for a Cluster being deleted: a plain
// page, with no reload, so it is not "Waking up" for ever.
func deletingPage(w http.ResponseWriter) {
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(http.StatusConflict)
	fmt.Fprintf(w, `%s<title>Being deleted · quark8s</title>%s
<div style="max-width:640px;margin:0 auto"><h1>Being deleted</h1><div class="box"><p>This Cluster is being deleted.</p></div></div>%s`,
		pageHead, pageBar, pageEnd)
}

// statusPage is a 503 in the settings theme that reloads itself every wakeRetry seconds, like updatingPage.
func statusPage(w http.ResponseWriter, title, heading, bodyHTML string) {
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.WriteHeader(http.StatusServiceUnavailable)
	fmt.Fprintf(w, `%s<title>%s · quark8s</title><meta http-equiv="refresh" content="%s">%s
<div style="max-width:640px;margin:0 auto"><h1>%s</h1><div class="box">%s</div></div>%s`,
		pageHead, html.EscapeString(title), wakeRetry, pageBar, html.EscapeString(heading), bodyHTML, pageEnd)
}

// shortErr keeps the page readable: the last part of a wrapped gRPC/dial error, at most 160 characters.
func shortErr(err error) string {
	s := err.Error()
	if i := strings.LastIndex(s, "desc = "); i >= 0 {
		s = s[i+len("desc = "):]
	}
	if len(s) > 160 {
		s = s[:160] + "…"
	}
	return s
}
