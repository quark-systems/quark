package main

import (
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"net/url"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
	ateapi "go.ate.dev/substrate/api/ateapi/v1"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

var idleNow = time.Date(2026, 11, 21, 12, 0, 0, 0, time.UTC)

type fakeIdleActors struct {
	mu        sync.Mutex
	state     ateapi.ActorState
	act       quarkActivity
	probeErr  error
	resumeErr error
	// suspendErr fails Suspend, leaving the actor in suspendLeaves (unless unspecified).
	suspendErr    error
	suspendLeaves ateapi.ActorState
	sigterm       time.Time // GET /eviction; not recorded in calls (every RUNNING check makes it)
	calls         []string
}

func (f *fakeIdleActors) rec(c string) {
	f.mu.Lock()
	f.calls = append(f.calls, c)
	f.mu.Unlock()
}
func (f *fakeIdleActors) ActorState(context.Context, actorRef) (ateapi.ActorState, error) {
	return f.state, nil
}
func (f *fakeIdleActors) Suspend(context.Context, actorRef) error {
	f.rec("suspend")
	if f.suspendErr != nil && f.suspendLeaves != ateapi.ActorState_ACTOR_STATE_UNSPECIFIED {
		f.state = f.suspendLeaves
	}
	return f.suspendErr
}
func (f *fakeIdleActors) FinishSuspend(context.Context, actorRef) error {
	f.rec("finish-suspend")
	return nil
}
func (f *fakeIdleActors) Resume(context.Context, actorRef) error { f.rec("resume"); return f.resumeErr }
func (f *fakeIdleActors) Eviction(context.Context, actorRef) (time.Time, error) {
	return f.sigterm, nil
}
func (f *fakeIdleActors) Activity(context.Context, actorRef) (quarkActivity, error) {
	f.rec("probe")
	return f.act, f.probeErr
}

type fakeIdleStore struct {
	mu     sync.Mutex
	leased bool
	ws     []idleWorkspace
	bed    map[actorRef]bedrockActivity
	calls  []string
	wake   time.Time // last MarkSuspended wake
}

func (f *fakeIdleStore) rec(c string) {
	f.mu.Lock()
	f.calls = append(f.calls, c)
	f.mu.Unlock()
}
func (f *fakeIdleStore) Lease(context.Context, string, time.Time) (bool, error) { return f.leased, nil }
func (f *fakeIdleStore) Workspaces(context.Context) ([]idleWorkspace, error)    { return f.ws, nil }
func (f *fakeIdleStore) Bedrock(context.Context, []actorRef) (map[actorRef]bedrockActivity, error) {
	return f.bed, nil
}
func (f *fakeIdleStore) MarkAwake(context.Context, string, time.Time) error {
	f.rec("awake")
	return nil
}
func (f *fakeIdleStore) MarkAsleep(context.Context, string) error { f.rec("asleep"); return nil }
func (f *fakeIdleStore) MarkSuspended(_ context.Context, _ string, _, wake time.Time) error {
	f.rec("suspended")
	f.wake = wake
	return nil
}
func (f *fakeIdleStore) ClearWake(context.Context, string) error { f.rec("clear-wake"); return nil }
func (f *fakeIdleStore) Release(context.Context, string) error   { f.rec("release"); return nil }
func (f *fakeIdleStore) MarkEvicted(_ context.Context, _ string, _, wake time.Time) error {
	f.rec("evicted")
	f.wake = wake
	return nil
}
func (f *fakeIdleStore) SeedSSOSeen(_ context.Context, _ string, _ time.Time) error {
	f.rec("seed-sso")
	return nil
}

func idleSetup(w idleWorkspace, state ateapi.ActorState, act quarkActivity, bed *bedrockActivity) (*idleController, *fakeIdleActors, *fakeIdleStore, *[]requestLog) {
	if w.User == "" {
		w.User, w.Email, w.Ref, w.Status = "jane", "jane@example.org", actorRef{"u-jane", "workspace"}, statusReady
	}
	st := &fakeIdleStore{leased: true, ws: []idleWorkspace{w}, bed: map[actorRef]bedrockActivity{}}
	if bed != nil {
		st.bed[w.Ref] = *bed
	}
	ac := &fakeIdleActors{state: state, act: act}
	var logs []requestLog
	var mu sync.Mutex
	c := &idleController{cfg: idleConfig{def: 30 * time.Minute, max: 4 * time.Hour, every: time.Minute}, store: st, actors: ac,
		holder: "gw-1", now: func() time.Time { return idleNow },
		log: func(e requestLog) { mu.Lock(); logs = append(logs, e); mu.Unlock() }}
	return c, ac, st, &logs
}

func ago(d time.Duration) time.Time { return idleNow.Add(-d) }

func TestIdleDecisions(t *testing.T) {
	running := ateapi.ActorState_ACTOR_STATE_RUNNING
	quiet := quarkActivity{LastActivity: ago(45 * time.Minute).Unix()}
	cases := []struct {
		name    string
		w       idleWorkspace
		act     quarkActivity
		bed     *bedrockActivity
		probe   error
		actors  []string // calls on the actors
		store   []string // writes to the store
		wantLog string   // substring of the logged detail; "" = no log
	}{
		{name: "first sight starts the clock", w: idleWorkspace{}, act: quiet,
			store: []string{"awake"}},
		{name: "quiet past the timeout", w: idleWorkspace{AwakeSince: ago(2 * time.Hour)}, act: quiet,
			actors: []string{"probe", "suspend"}, store: []string{"suspended"}, wantLog: "quiet 45m0s"},
		{name: "resumed recently: awake clock wins, no probe", w: idleWorkspace{AwakeSince: ago(10 * time.Minute)}, act: quiet},
		{name: "recent Quark event", w: idleWorkspace{AwakeSince: ago(2 * time.Hour)}, act: quarkActivity{LastActivity: ago(5 * time.Minute).Unix()},
			actors: []string{"probe"}},
		{name: "bedrock in flight", w: idleWorkspace{AwakeSince: ago(2 * time.Hour)}, act: quiet,
			bed: &bedrockActivity{InFlight: 1, Last: ago(40 * time.Minute)}},
		{name: "bedrock recent", w: idleWorkspace{AwakeSince: ago(2 * time.Hour)}, act: quiet,
			bed: &bedrockActivity{Last: ago(10 * time.Minute)}},
		{name: "stale in_flight (crashed proxy pod)", w: idleWorkspace{AwakeSince: ago(3 * time.Hour)}, act: quiet,
			bed: &bedrockActivity{InFlight: 1, Last: ago(2 * time.Hour)}, actors: []string{"probe", "suspend"}, store: []string{"suspended"}, wantLog: "quiet"},
		{name: "busy run with no events for a while (long build)", w: idleWorkspace{AwakeSince: ago(5 * time.Hour)},
			act: quarkActivity{Busy: true, LastActivity: ago(2 * time.Hour).Unix()}, actors: []string{"probe"}},
		{name: "busy run stuck", w: idleWorkspace{AwakeSince: ago(10 * time.Hour)},
			act: quarkActivity{Busy: true, LastActivity: ago(7 * time.Hour).Unix()}, actors: []string{"probe", "suspend"}, store: []string{"suspended"}, wantLog: "quiet 7h"},
		{name: "waiting on the user counts as idle", w: idleWorkspace{AwakeSince: ago(2 * time.Hour)},
			act: quarkActivity{Waiting: true, LastActivity: ago(45 * time.Minute).Unix()}, actors: []string{"probe", "suspend"}, store: []string{"suspended"}, wantLog: "waiting for input"},
		{name: "probe fails (older image): never suspend", w: idleWorkspace{AwakeSince: ago(2 * time.Hour)}, probe: errors.New("HTTP 404"),
			actors: []string{"probe"}},
		{name: "user's longer timeout", w: idleWorkspace{AwakeSince: ago(2 * time.Hour), Timeout: 4 * time.Hour}, act: quiet},
		{name: "user's timeout above the ceiling is capped", w: idleWorkspace{AwakeSince: ago(5 * time.Hour), Timeout: 12 * time.Hour},
			act: quarkActivity{LastActivity: ago(4*time.Hour + time.Minute).Unix()}, actors: []string{"probe", "suspend"}, store: []string{"suspended"}, wantLog: "quiet 4h1m"},
		{name: "scheduled task due soon", w: idleWorkspace{AwakeSince: ago(2 * time.Hour)},
			act: quarkActivity{LastActivity: quiet.LastActivity, NextScheduled: idleNow.Add(3 * time.Minute).Unix()}, actors: []string{"probe"}},
		{name: "scheduled task later: suspend and wake", w: idleWorkspace{AwakeSince: ago(2 * time.Hour)},
			act:    quarkActivity{LastActivity: quiet.LastActivity, NextScheduled: idleNow.Add(time.Hour).Unix()},
			actors: []string{"probe", "suspend"}, store: []string{"suspended"}, wantLog: "wakes 2026-11-21T13:00:00Z"},
		{name: "not ready: hands off", w: idleWorkspace{User: "jane", Ref: actorRef{"u-jane", "workspace"}, Status: statusUpdating, AwakeSince: ago(2 * time.Hour)}, act: quiet},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			c, ac, st, logs := idleSetup(tc.w, running, tc.act, tc.bed)
			ac.probeErr = tc.probe
			c.tick(context.Background())
			if !slices.Equal(ac.calls, tc.actors) || !slices.Equal(st.calls, tc.store) {
				t.Fatalf("actors %v store %v, want %v %v", ac.calls, st.calls, tc.actors, tc.store)
			}
			switch {
			case tc.wantLog == "" && len(*logs) != 0:
				t.Fatalf("logged %+v", *logs)
			case tc.wantLog != "" && (len(*logs) != 1 || (*logs)[0].Action != "idle-suspend" || !strings.Contains((*logs)[0].Detail, tc.wantLog)):
				t.Fatalf("log %+v, want detail with %q", *logs, tc.wantLog)
			}
		})
	}
}

func TestEviction(t *testing.T) {
	running := ateapi.ActorState_ACTOR_STATE_RUNNING
	quiet := quarkActivity{LastActivity: ago(45 * time.Minute).Unix()}
	cases := []struct {
		name      string
		w         idleWorkspace
		sigterm   time.Time
		act       quarkActivity
		bed       *bedrockActivity
		resumeErr error
		idleOff   bool
		actors    []string
		store     []string
		wake      time.Time // MarkEvicted's wake
		wantLog   string    // substring of the evict-suspend detail; "" = no log
	}{
		{name: "no SIGTERM: idle checks as usual", w: idleWorkspace{AwakeSince: ago(10 * time.Minute)}, act: quiet},
		{name: "SIGTERM, quiet: suspend, stay suspended", w: idleWorkspace{AwakeSince: ago(10 * time.Minute)}, sigterm: ago(time.Minute), act: quiet,
			actors: []string{"probe", "suspend"}, store: []string{"evicted"}, wantLog: "SIGTERM 1m0s ago"},
		{name: "before first sight of the clock", sigterm: ago(time.Minute), act: quiet,
			actors: []string{"probe", "suspend"}, store: []string{"evicted"}, wantLog: "SIGTERM"},
		{name: "already handled (memory snapshot kept the record)", w: idleWorkspace{AwakeSince: ago(10 * time.Minute), Evicted: ago(time.Hour)},
			sigterm: ago(time.Hour + time.Minute), act: quiet},
		{name: "a later SIGTERM is new", w: idleWorkspace{AwakeSince: ago(10 * time.Minute), Evicted: ago(time.Hour)},
			sigterm: ago(time.Minute), act: quiet, actors: []string{"probe", "suspend"}, store: []string{"evicted"}, wantLog: "SIGTERM"},
		{name: "Quark run in progress: suspend and resume", w: idleWorkspace{AwakeSince: ago(time.Hour)}, sigterm: ago(time.Minute),
			act: quarkActivity{Busy: true, LastActivity: ago(time.Minute).Unix()}, actors: []string{"probe", "suspend", "resume"}, store: []string{"evicted"},
			wantLog: "was working: resuming"},
		{name: "pool full: resume later through the wake path", w: idleWorkspace{AwakeSince: ago(time.Hour)}, sigterm: ago(time.Minute),
			act: quarkActivity{Busy: true, LastActivity: ago(time.Minute).Unix()}, resumeErr: status.Error(codes.ResourceExhausted, "no worker"),
			actors: []string{"probe", "suspend", "resume"}, store: []string{"evicted"}, wake: idleNow, wantLog: "retrying"},
		{name: "Bedrock stream: wait", w: idleWorkspace{AwakeSince: ago(time.Hour)}, sigterm: ago(3 * time.Minute), act: quiet,
			bed: &bedrockActivity{InFlight: 1, Last: ago(time.Minute)}},
		{name: "Bedrock stream past the wait: suspend and resume", w: idleWorkspace{AwakeSince: ago(time.Hour)}, sigterm: ago(evictBedrockWait),
			act: quiet, bed: &bedrockActivity{InFlight: 1, Last: ago(time.Minute)}, actors: []string{"probe", "suspend", "resume"},
			store: []string{"evicted"}, wantLog: "resuming"},
		{name: "scheduled task: wake for it", w: idleWorkspace{AwakeSince: ago(time.Hour)}, sigterm: ago(time.Minute),
			act: quarkActivity{NextScheduled: idleNow.Add(3 * time.Minute).Unix()}, actors: []string{"probe", "suspend"}, store: []string{"evicted"},
			wake: idleNow.Add(3 * time.Minute), wantLog: "wakes 2026-11-21T12:03:00Z"},
		{name: "idle suspend off: evictions still handled", idleOff: true, w: idleWorkspace{AwakeSince: ago(10 * time.Minute)},
			sigterm: ago(time.Minute), act: quiet, actors: []string{"probe", "suspend"}, store: []string{"evicted"}, wantLog: "SIGTERM"},
		{name: "idle suspend off: no idle checks", idleOff: true, w: idleWorkspace{AwakeSince: ago(2 * time.Hour)}, act: quiet},
		{name: "not ready: hands off", w: idleWorkspace{User: "jane", Ref: actorRef{"u-jane", "workspace"}, Status: statusUpdating},
			sigterm: ago(time.Minute), act: quiet},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			c, ac, st, logs := idleSetup(tc.w, running, tc.act, tc.bed)
			ac.sigterm, ac.resumeErr = tc.sigterm, tc.resumeErr
			if tc.idleOff {
				c.cfg.def = 0
			}
			c.tick(context.Background())
			if !slices.Equal(ac.calls, tc.actors) || !slices.Equal(st.calls, tc.store) || !st.wake.Equal(tc.wake) {
				t.Fatalf("actors %v store %v wake %v, want %v %v %v", ac.calls, st.calls, st.wake, tc.actors, tc.store, tc.wake)
			}
			switch {
			case tc.wantLog == "" && len(*logs) != 0:
				t.Fatalf("logged %+v", *logs)
			case tc.wantLog != "" && (len(*logs) != 1 || (*logs)[0].Action != "evict-suspend" || !strings.Contains((*logs)[0].Detail, tc.wantLog)):
				t.Fatalf("log %+v, want detail with %q", *logs, tc.wantLog)
			}
		})
	}
}

func TestIdleReleasesLease(t *testing.T) {
	c, _, st, _ := idleSetup(idleWorkspace{}, ateapi.ActorState_ACTOR_STATE_SUSPENDED, quarkActivity{}, nil)
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	c.run(ctx)
	if !slices.Contains(st.calls, "release") {
		t.Fatalf("store %v", st.calls)
	}
}

func TestIdleScheduledWake(t *testing.T) {
	suspended := ateapi.ActorState_ACTOR_STATE_SUSPENDED
	t.Run("records the wake on suspend, not an overdue one", func(t *testing.T) {
		for _, next := range []time.Time{idleNow.Add(time.Hour), ago(time.Minute)} {
			c, _, st, _ := idleSetup(idleWorkspace{}, ateapi.ActorState_ACTOR_STATE_RUNNING,
				quarkActivity{LastActivity: ago(time.Hour).Unix(), NextScheduled: next.Unix()}, nil)
			st.ws[0].AwakeSince = ago(2 * time.Hour)
			c.tick(context.Background())
			if want := next; (next.Before(idleNow) && !st.wake.IsZero()) || (next.After(idleNow) && !st.wake.Equal(want)) {
				t.Fatalf("next %v: wake %v", next, st.wake)
			}
		}
	})
	t.Run("wakes shortly before", func(t *testing.T) {
		c, ac, st, logs := idleSetup(idleWorkspace{}, suspended, quarkActivity{}, nil)
		st.ws[0].WakeAt = idleNow.Add(time.Minute)
		c.tick(context.Background())
		if !slices.Equal(ac.calls, []string{"resume"}) || !slices.Equal(st.calls, []string{"clear-wake"}) || len(*logs) != 1 || (*logs)[0].Action != "scheduled-wake" {
			t.Fatalf("actors %v store %v logs %+v", ac.calls, st.calls, *logs)
		}
	})
	t.Run("not yet", func(t *testing.T) {
		c, ac, st, _ := idleSetup(idleWorkspace{}, suspended, quarkActivity{}, nil)
		st.ws[0].WakeAt = idleNow.Add(10 * time.Minute)
		c.tick(context.Background())
		if len(ac.calls)+len(st.calls) != 0 {
			t.Fatalf("actors %v store %v", ac.calls, st.calls)
		}
	})
	t.Run("pool full: retry, then give up", func(t *testing.T) {
		c, ac, st, logs := idleSetup(idleWorkspace{}, suspended, quarkActivity{}, nil)
		ac.resumeErr = status.Error(codes.ResourceExhausted, "no worker")
		st.ws[0].WakeAt = ago(10 * time.Minute)
		c.tick(context.Background())
		if len(st.calls) != 0 || len(*logs) != 0 {
			t.Fatalf("gave up early: store %v logs %+v", st.calls, *logs)
		}
		st.ws[0].WakeAt, st.ws[0].KeepResuming = ago(2*time.Hour), true
		c.tick(context.Background())
		if len(st.calls) != 0 || len(*logs) != 0 {
			t.Fatalf("gave up a core the keeper was bringing back: store %v logs %+v", st.calls, *logs)
		}
		st.ws[0].KeepResuming = false
		c.tick(context.Background())
		if !slices.Equal(st.calls, []string{"clear-wake"}) || len(*logs) != 1 || (*logs)[0].Result != "failed" {
			t.Fatalf("store %v logs %+v", st.calls, *logs)
		}
	})
	t.Run("suspended by someone else clears the clock", func(t *testing.T) {
		c, ac, st, _ := idleSetup(idleWorkspace{}, suspended, quarkActivity{}, nil)
		st.ws[0].AwakeSince = ago(time.Hour)
		c.tick(context.Background())
		if len(ac.calls) != 0 || !slices.Equal(st.calls, []string{"asleep"}) {
			t.Fatalf("actors %v store %v", ac.calls, st.calls)
		}
	})
}

func TestIdleNeedsLease(t *testing.T) {
	c, ac, st, _ := idleSetup(idleWorkspace{}, ateapi.ActorState_ACTOR_STATE_RUNNING, quarkActivity{}, nil)
	st.leased = false
	st.ws[0].AwakeSince = ago(2 * time.Hour)
	c.tick(context.Background())
	if len(ac.calls)+len(st.calls) != 0 {
		t.Fatalf("acted without the lease: %v %v", ac.calls, st.calls)
	}
}

func TestIdleConfig(t *testing.T) {
	c := idleConfig{def: 30 * time.Minute, max: time.Hour}
	for _, tc := range []struct{ user, want time.Duration }{{0, 30 * time.Minute}, {15 * time.Minute, 15 * time.Minute}, {4 * time.Hour, time.Hour}} {
		if got := c.timeout(tc.user); got != tc.want {
			t.Errorf("timeout(%v) = %v, want %v", tc.user, got, tc.want)
		}
	}
	if got := c.choices(); !slices.Equal(got, []time.Duration{15 * time.Minute, 30 * time.Minute, time.Hour}) {
		t.Errorf("choices %v", got)
	}
	if (idleConfig{}).timeout(time.Hour) != 0 {
		t.Error("off still has a timeout")
	}
	if fmtIdle(90*time.Minute) != "90 min" || fmtIdle(2*time.Hour) != "2 h" {
		t.Error("fmtIdle")
	}
	t.Setenv("IDLE_TIMEOUT", "0")
	if c, err := idleFromEnv(); err != nil || c.def != 0 {
		t.Errorf("IDLE_TIMEOUT=0: %+v %v", c, err)
	}
	t.Setenv("IDLE_TIMEOUT", "8h")
	if _, err := idleFromEnv(); err == nil {
		t.Error("IDLE_TIMEOUT above IDLE_TIMEOUT_MAX accepted")
	}
}

func idleForm(g http.Handler, email, v string) *httptest.ResponseRecorder {
	r := httptest.NewRequest(http.MethodPost, "/quark8s/idle", strings.NewReader(url.Values{"timeout": {v}}.Encode()))
	r.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	r.Host, r.Header["Origin"] = "t4.example", []string{"https://t4.example"}
	r.Header.Set("X-Forwarded-Email", email)
	r.AddCookie(&http.Cookie{Name: noticeCookie, Value: noticeVersion})
	w := httptest.NewRecorder()
	g.ServeHTTP(w, r)
	return w
}

func TestIdleSettings(t *testing.T) {
	const email = "jane.doe@example.org"
	reg := newMemRegistry(map[string]string{email: "jane-doe"})
	g := newGateway("X-Forwarded-Email", reg, &fakeProv{}, 8080, &routerDialer{})
	if w := onboardReq(g, http.MethodGet, "/quark8s/settings", email, ""); strings.Contains(w.Body.String(), `id="idle"`) {
		t.Fatal("idle section shown while idle suspend is off")
	}
	if w := idleForm(g, email, "60"); w.Code != http.StatusForbidden { // unrouted POSTs are refused, like /quark8s/bob without keys
		t.Fatalf("POST with idle off: %d", w.Code)
	}
	g.idle = &idleConfig{def: 30 * time.Minute, max: 2 * time.Hour, every: time.Minute}
	w := onboardReq(g, http.MethodGet, "/quark8s/settings", email, "")
	if b := w.Body.String(); !strings.Contains(b, `id="idle"`) || !strings.Contains(b, `<option value="" selected>Default (30 min)</option>`) || strings.Contains(b, `value="240"`) {
		t.Fatalf("settings: %s", b)
	}
	if w := idleForm(g, email, "240"); !strings.Contains(w.Body.String(), "Pick one of the listed times") || reg.ws[email].IdleTimeout != 0 {
		t.Fatalf("above the ceiling accepted: %s", w.Body)
	}
	if w := idleForm(g, email, "60"); !strings.Contains(w.Body.String(), "pauses after 1 h") || reg.ws[email].IdleTimeout != time.Hour ||
		!strings.Contains(w.Body.String(), `<option value="60" selected>1 h</option>`) {
		t.Fatalf("save: %s", w.Body)
	}
	if w := idleForm(g, email, ""); !strings.Contains(w.Body.String(), "pauses after 30 min") || reg.ws[email].IdleTimeout != 0 {
		t.Fatalf("back to default: %s", w.Body)
	}
}

// --- DynamoDB store ---

type fakeIdleDDB struct {
	mu      sync.Mutex
	leaseCF bool
	updCF   bool
	scan    []map[string]types.AttributeValue
	updates []*dynamodb.UpdateItemInput
	puts    []*dynamodb.PutItemInput
	batch   map[string]map[string]types.AttributeValue
	// get returns the item for a GetItem by pk; nil: none.
	get map[string]map[string]types.AttributeValue
}

func (f *fakeIdleDDB) GetItem(_ context.Context, in *dynamodb.GetItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.GetItemOutput, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	k, _ := in.Key["pk"].(*types.AttributeValueMemberS)
	out := &dynamodb.GetItemOutput{Item: map[string]types.AttributeValue{}}
	if it, ok := f.get[k.Value]; ok {
		if in.ProjectionExpression != nil {
			for _, attr := range strings.Split(aws.ToString(in.ProjectionExpression), ", ") {
				if v, ok := it[attr]; ok {
					out.Item[attr] = v
				}
			}
		} else {
			out.Item = it
		}
	}
	return out, nil
}

func (f *fakeIdleDDB) Scan(context.Context, *dynamodb.ScanInput, ...func(*dynamodb.Options)) (*dynamodb.ScanOutput, error) {
	return &dynamodb.ScanOutput{Items: f.scan}, nil
}
func (f *fakeIdleDDB) BatchGetItem(_ context.Context, in *dynamodb.BatchGetItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.BatchGetItemOutput, error) {
	out := &dynamodb.BatchGetItemOutput{Responses: map[string][]map[string]types.AttributeValue{}}
	for tbl, ka := range in.RequestItems {
		for _, k := range ka.Keys {
			if it, ok := f.batch[str(k, "pk")]; ok {
				out.Responses[tbl] = append(out.Responses[tbl], it)
			}
		}
	}
	return out, nil
}
func (f *fakeIdleDDB) PutItem(_ context.Context, in *dynamodb.PutItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.PutItemOutput, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.puts = append(f.puts, in)
	if f.leaseCF {
		return nil, &types.ConditionalCheckFailedException{Message: aws.String("held")}
	}
	return &dynamodb.PutItemOutput{}, nil
}
func (f *fakeIdleDDB) UpdateItem(_ context.Context, in *dynamodb.UpdateItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.UpdateItemOutput, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.updates = append(f.updates, in)
	if f.updCF {
		return nil, &types.ConditionalCheckFailedException{Message: aws.String("changed")}
	}
	return &dynamodb.UpdateItemOutput{}, nil
}

func TestDDBIdleStore(t *testing.T) {
	f := &fakeIdleDDB{
		scan: []map[string]types.AttributeValue{
			{"pk": s("META#workspaces"), "n": n(2)},
			{"pk": s("USER#jane"), "email": s("jane@example.org"), "ws_atespace": s("u-jane"), "ws_actor": s("workspace"), "ws_status": s("ready"),
				"idle_timeout_min": n(60), "idle_awake_since": n(idleNow.Unix()), "idle_wake_at": n(idleNow.Add(time.Hour).Unix()),
				"evict_suspended": n(ago(time.Hour).Unix())},
			{"pk": s("USER#gh-only"), "github_login": s("octo")},
			{"pk": s("USER#bad"), "email": s("bad@example.org"), "ws_atespace": s("U_bad"), "ws_actor": s("workspace")},
			// Extra workspaces (extra.go): jane's takes her timeout; an orphan or one outside its owner's atespace is skipped.
			{"pk": s("WS#jane#kc"), "email": s("jane@example.org"), "user": s("jane"), "ws_atespace": s("u-jane"), "ws_actor": s("kc"),
				"ws_status": s("ready"), "idle_awake_since": n(ago(time.Minute).Unix())},
			{"pk": s("WS#nobody#x"), "email": s("x@example.org"), "user": s("nobody"), "ws_atespace": s("u-nobody"), "ws_actor": s("x"), "ws_status": s("ready")},
			{"pk": s("WS#jane#evil"), "email": s("jane@example.org"), "user": s("jane"), "ws_atespace": s("u-joe"), "ws_actor": s("evil"), "ws_status": s("ready")},
		},
		batch: map[string]map[string]types.AttributeValue{
			"actor:activity:u-jane/workspace": {"pk": s("actor:activity:u-jane/workspace"), "in_flight": n(1), "last_ts": n(idleNow.Unix())},
		},
	}
	d := &ddbIdleStore{ddb: f, users: "users", realtime: "rt", now: func() time.Time { return idleNow }}
	ctx := context.Background()

	ws, err := d.Workspaces(ctx)
	want := idleWorkspace{User: "jane", Email: "jane@example.org", Ref: actorRef{"u-jane", "workspace"}, Status: statusReady,
		Timeout: time.Hour, AwakeSince: idleNow, WakeAt: idleNow.Add(time.Hour)}
	if len(ws) == 2 {
		if x := ws[1]; x.Key != "WS#jane#kc" || x.User != "jane" || x.Ref != (actorRef{"u-jane", "kc"}) || x.Timeout != time.Hour ||
			!x.AwakeSince.Equal(ago(time.Minute)) || ws[0].Key != "USER#jane" {
			t.Errorf("extra workspace %+v", x)
		}
	}
	if err != nil || len(ws) != 2 || ws[0].User != want.User || ws[0].Ref != want.Ref || ws[0].Timeout != want.Timeout ||
		!ws[0].AwakeSince.Equal(want.AwakeSince) || !ws[0].WakeAt.Equal(want.WakeAt) || !ws[0].Evicted.Equal(ago(time.Hour)) {
		t.Fatalf("workspaces %+v %v", ws, err)
	}
	bed, err := d.Bedrock(ctx, []actorRef{{"u-jane", "workspace"}, {"u-joe", "workspace"}})
	if b := bed[actorRef{"u-jane", "workspace"}]; err != nil || len(bed) != 1 || b.InFlight != 1 || !b.Last.Equal(idleNow) {
		t.Fatalf("bedrock %+v %v", bed, err)
	}

	if ok, err := d.Lease(ctx, "gw-1", idleNow.Add(time.Minute)); !ok || err != nil {
		t.Fatalf("lease: %v %v", ok, err)
	}
	f.leaseCF = true
	if ok, err := d.Lease(ctx, "gw-2", idleNow.Add(time.Minute)); ok || err != nil {
		t.Fatalf("lease held elsewhere: %v %v", ok, err)
	}
	if c := aws.ToString(f.puts[0].ConditionExpression); !strings.Contains(c, "#e < :now OR #h = :me") || str(f.puts[0].Item, "pk") != idleLeaseKey {
		t.Fatalf("lease put %+v", f.puts[0])
	}

	_ = d.MarkSuspended(ctx, "USER#jane", idleNow, time.Time{})
	_ = d.MarkSuspended(ctx, "USER#jane", idleNow, idleNow.Add(time.Hour))
	_ = d.MarkAwake(ctx, "USER#jane", idleNow)
	_ = d.MarkEvicted(ctx, "USER#jane", idleNow, time.Time{})
	_ = d.MarkEvicted(ctx, "USER#jane", idleNow, idleNow)
	for i, want := range []string{
		"SET idle_suspended = :at REMOVE idle_awake_since, idle_wake_at",
		"SET idle_suspended = :at, idle_wake_at = :w REMOVE idle_awake_since",
		"SET idle_awake_since = :t REMOVE idle_wake_at, keep_resuming",
		"SET evict_suspended = :at REMOVE idle_awake_since, idle_wake_at",
		"SET evict_suspended = :at, idle_wake_at = :w REMOVE idle_awake_since",
	} {
		u := f.updates[i]
		if aws.ToString(u.UpdateExpression) != want || str(u.Key, "pk") != "USER#jane" || aws.ToString(u.ConditionExpression) != "attribute_exists(email)" {
			t.Errorf("update %d: %s", i, aws.ToString(u.UpdateExpression))
		}
	}

	if err := d.Release(ctx, "gw-1"); err != nil {
		t.Fatal(err)
	}
	u := f.updates[len(f.updates)-1]
	if str(u.Key, "pk") != idleLeaseKey || aws.ToString(u.UpdateExpression) != "SET #e = :zero" ||
		aws.ToString(u.ConditionExpression) != "#h = :me" || str(u.ExpressionAttributeValues, ":me") != "gw-1" {
		t.Fatalf("release %+v", u)
	}
}

// A suspend left part-way is finished by later ticks, which don't know what it was for: its wake is recorded at once.
func TestASuspendLeftPartWayKeepsItsWake(t *testing.T) {
	next := idleNow.Add(2 * time.Hour)
	quiet := quarkActivity{LastActivity: ago(45 * time.Minute).Unix(), NextScheduled: next.Unix()}
	busy := quarkActivity{LastActivity: ago(time.Minute).Unix(), Busy: true}
	suspending, running := ateapi.ActorState_ACTOR_STATE_SUSPENDING, ateapi.ActorState_ACTOR_STATE_RUNNING
	for _, tc := range []struct {
		name    string
		act     quarkActivity
		sigterm time.Time
		leaves  ateapi.ActorState
		store   []string
		wake    time.Time
	}{
		{"idle", quiet, time.Time{}, suspending, []string{"suspended"}, next},
		{"idle, never began", quiet, time.Time{}, running, nil, time.Time{}},
		{"eviction", quiet, ago(time.Minute), suspending, []string{"evicted"}, next},
		{"eviction mid-run: back at once", busy, ago(time.Minute), suspending, []string{"evicted"}, idleNow},
		{"eviction, never began: tried again", busy, ago(time.Minute), running, nil, time.Time{}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			c, ac, st, _ := idleSetup(idleWorkspace{AwakeSince: ago(time.Hour)}, running, tc.act, nil)
			ac.sigterm, ac.suspendErr, ac.suspendLeaves = tc.sigterm, status.Error(codes.DeadlineExceeded, "uploading"), tc.leaves
			c.tick(context.Background())
			if !slices.Equal(st.calls, tc.store) || !st.wake.Equal(tc.wake) {
				t.Errorf("store %v, wake %v; want %v, %v", st.calls, st.wake, tc.store, tc.wake)
			}
		})
	}
}

func TestProvisionerEviction(t *testing.T) {
	var code int
	var body string
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/eviction" || r.Host != "workspace.u-jane:8081" {
			t.Errorf("request %s %s", r.Host, r.URL.Path)
		}
		w.WriteHeader(code)
		_, _ = w.Write([]byte(body))
	}))
	defer srv.Close()
	u, _ := url.Parse(srv.URL)
	p := &ateProvisioner{pairPort: 8081, pair: &http.Client{Transport: &http.Transport{Proxy: http.ProxyURL(u)}}}
	ref := actorRef{"u-jane", "workspace"}
	for _, tc := range []struct {
		code    int
		body    string
		want    time.Time
		wantErr bool
	}{
		{200, `{"sigterm": 1795298969}`, time.Unix(1795298969, 0), false},
		{200, `{"sigterm": 0}`, time.Time{}, false},
		{404, "", time.Time{}, false}, // image without the endpoint
		{500, "", time.Time{}, true},
		{200, `{"sigterm": "x"}`, time.Time{}, true},
	} {
		code, body = tc.code, tc.body
		got, err := p.Eviction(context.Background(), ref)
		if !got.Equal(tc.want) || (err != nil) != tc.wantErr {
			t.Errorf("HTTP %d %s: %v %v", tc.code, tc.body, got, err)
		}
	}
}

func TestIdleSuspendsAQuarkCluster(t *testing.T) {
	w := idleWorkspace{Key: "CLUSTER#dp_abc", User: "dp_abc", Ref: clusterRef("dp_abc"), Status: statusReady,
		Timeout: 10 * time.Minute, Cluster: true}
	c, ac, st, logs := idleSetup(w, ateapi.ActorState_ACTOR_STATE_RUNNING, quarkActivity{LastActivity: ago(15 * time.Minute).Unix()}, nil)
	c.cfg.ssoStaleAfter = 24 * time.Hour
	woke := false
	c.onAwake = func(context.Context, string) { woke = true }
	c.tick(context.Background()) // first sight: the clock starts; no SSO seed, no SSH key push
	if !slices.Equal(st.calls, []string{"awake"}) || woke {
		t.Fatalf("first sight: store %v, onAwake %v", st.calls, woke)
	}
	st.calls = nil
	st.ws[0].AwakeSince = ago(20 * time.Minute)
	c.tick(context.Background())
	if !slices.Equal(ac.calls, []string{"probe", "suspend"}) || !slices.Equal(st.calls, []string{"suspended"}) || len(*logs) != 1 {
		t.Fatalf("quiet for its 10 minutes: actors %v store %v logs %+v", ac.calls, st.calls, *logs)
	}
}

func TestDDBIdleStoreFindsQuarkClusters(t *testing.T) {
	f := &fakeIdleDDB{scan: []map[string]types.AttributeValue{
		{"pk": s("CLUSTER#dp_abc"), "key_ct": s("x"), "idle_awake_since": n(idleNow.Unix()), "idle_wake_at": n(idleNow.Add(time.Hour).Unix())},
		{"pk": s("CLUSTER#not-a-dp"), "key_ct": s("x")},
	}}
	d := &ddbIdleStore{ddb: f, users: "users", now: func() time.Time { return idleNow }, clusterTimeout: 10 * time.Minute}
	ws, err := d.Workspaces(context.Background())
	if err != nil || len(ws) != 1 {
		t.Fatalf("workspaces %+v %v", ws, err)
	}
	if x := ws[0]; x.Key != "CLUSTER#dp_abc" || !x.Cluster || x.Ref != clusterRef("dp_abc") || x.Status != statusReady ||
		x.Timeout != 10*time.Minute || !x.AwakeSince.Equal(idleNow) || !x.WakeAt.Equal(idleNow.Add(time.Hour)) {
		t.Fatalf("cluster %+v", x)
	}
	// A Cluster's item has no email: its writes are conditioned on the item existing instead.
	_ = d.MarkAwake(context.Background(), "CLUSTER#dp_abc", idleNow)
	if u := f.updates[len(f.updates)-1]; aws.ToString(u.ConditionExpression) != "attribute_exists(pk) AND attribute_not_exists(deleting_at)" || str(u.Key, "pk") != "CLUSTER#dp_abc" {
		t.Fatalf("mark awake %+v", u)
	}
}

// Someone using the Cluster's app (idle_seen) keeps it awake past its timeout, as a Quark event would.
func TestIdleKeepsAClusterAwakeWhileItsAppIsInUse(t *testing.T) {
	w := idleWorkspace{Key: "CLUSTER#dp_abc", User: "dp_abc", Ref: clusterRef("dp_abc"), Status: statusReady,
		Timeout: 10 * time.Minute, Cluster: true, AwakeSince: ago(time.Hour), Seen: ago(2 * time.Minute)}
	c, ac, st, _ := idleSetup(w, ateapi.ActorState_ACTOR_STATE_RUNNING, quarkActivity{LastActivity: ago(time.Hour).Unix()}, nil)
	c.tick(context.Background())
	if len(ac.calls) != 0 || len(st.calls) != 0 {
		t.Fatalf("in use 2 minutes ago: actors %v store %v", ac.calls, st.calls)
	}
	st.ws[0].Seen = ago(15 * time.Minute)
	c.tick(context.Background())
	if !slices.Equal(ac.calls, []string{"probe", "suspend"}) {
		t.Fatalf("last used 15 minutes ago: actors %v", ac.calls)
	}
}

func TestDDBIdleStoreReadsAndWritesClusterUse(t *testing.T) {
	f := &fakeIdleDDB{scan: []map[string]types.AttributeValue{
		{"pk": s("CLUSTER#dp_abc"), "key_ct": s("x"), "idle_seen": n(idleNow.Unix())},
	}}
	d := &ddbIdleStore{ddb: f, users: "users", now: func() time.Time { return idleNow }}
	ws, err := d.Workspaces(context.Background())
	if err != nil || len(ws) != 1 || !ws[0].Seen.Equal(idleNow) {
		t.Fatalf("workspaces %+v %v", ws, err)
	}
	if err := d.Seen(context.Background(), "dp_abc", idleNow); err != nil {
		t.Fatal(err)
	}
	u := f.updates[len(f.updates)-1]
	if str(u.Key, "pk") != "CLUSTER#dp_abc" || aws.ToString(u.UpdateExpression) != "SET idle_seen = :t" ||
		aws.ToString(u.ConditionExpression) != "attribute_exists(pk) AND attribute_not_exists(deleting_at)" {
		t.Fatalf("seen %+v", u)
	}
}

func TestDDBIdleStoreLeavesOutAMarkedCluster(t *testing.T) {
	f := &fakeIdleDDB{scan: []map[string]types.AttributeValue{
		{"pk": s("CLUSTER#dp_abc"), "key_ct": s("x"), "deleting_at": n(1)},
		{"pk": s("CLUSTER#dp_def"), "key_ct": s("x")},
		{"pk": s("CLUSTER#dp_gone"), "deleting_at": n(1), "deleted_at": n(2)},
	}}
	d := &ddbIdleStore{ddb: f, users: "users", now: func() time.Time { return idleNow }, clusterTimeout: 10 * time.Minute}
	ws, err := d.Workspaces(context.Background())
	if err != nil || len(ws) != 2 {
		t.Fatalf("workspaces %+v %v", ws, err)
	}
	byUser := map[string]idleWorkspace{}
	for _, w := range ws {
		byUser[w.User] = w
	}
	if !byUser["dp_abc"].Deleting.Equal(time.Unix(1, 0)) {
		t.Fatalf("marked cluster lost its Deleting time: %+v", byUser["dp_abc"])
	}
	if !byUser["dp_def"].Deleting.IsZero() {
		t.Fatalf("unmarked cluster has a Deleting time: %+v", byUser["dp_def"])
	}
	f.get = map[string]map[string]types.AttributeValue{
		"CLUSTER#dp_abc": {"pk": s("CLUSTER#dp_abc"), "deleting_at": n(1)},
		"CLUSTER#dp_def": {"pk": s("CLUSTER#dp_def")},
	}
	if exists, marked, err := d.Entry(context.Background(), "dp_abc"); err != nil || !exists || !marked {
		t.Fatalf("entry dp_abc: %v %v %v", exists, marked, err)
	}
	if exists, marked, err := d.Entry(context.Background(), "dp_def"); err != nil || !exists || marked {
		t.Fatalf("entry dp_def: %v %v %v", exists, marked, err)
	}
}

func markedCluster(w idleWorkspace, deleting time.Time) idleWorkspace {
	w.Cluster, w.Key, w.User, w.Ref, w.Status = true, "CLUSTER#dp_abc", "dp_abc", clusterRef("dp_abc"), statusReady
	w.Deleting = deleting
	return w
}

func TestIdleMarkedCluster(t *testing.T) {
	running := ateapi.ActorState_ACTOR_STATE_RUNNING
	suspending := ateapi.ActorState_ACTOR_STATE_SUSPENDING
	suspended := ateapi.ActorState_ACTOR_STATE_SUSPENDED
	cases := []struct {
		name     string
		state    ateapi.ActorState
		deleting time.Time
		wake     time.Time
		act      quarkActivity
		want     []string
	}{
		{"fresh mark leaves it alone", running, ago(9 * time.Minute), time.Time{}, quarkActivity{Busy: true}, nil},
		{"running past grace suspends, busy or not", running, ago(11 * time.Minute), time.Time{}, quarkActivity{Busy: true}, []string{"suspend"}},
		{"suspending finishes", suspending, ago(11 * time.Minute), time.Time{}, quarkActivity{}, []string{"finish-suspend"}},
		{"suspended never wakes", suspended, ago(11 * time.Minute), idleNow, quarkActivity{}, nil},
		{"suspended ignores a due wake", suspended, ago(11 * time.Minute), ago(time.Hour), quarkActivity{}, nil},
		{"running without awake-since suspends", running, ago(11 * time.Minute), time.Time{}, quarkActivity{}, []string{"suspend"}},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			w := markedCluster(idleWorkspace{Timeout: 30 * time.Minute, WakeAt: tc.wake}, tc.deleting)
			c, ac, st, _ := idleSetup(w, tc.state, tc.act, nil)
			c.check(context.Background(), w, bedrockActivity{}, idleNow)
			if !slices.Equal(ac.calls, tc.want) || len(st.calls) != 0 {
				t.Fatalf("actor calls %v, store calls %v, want %v and none", ac.calls, st.calls, tc.want)
			}
		})
	}
	// A busy marked core with an eviction signal ends asleep: no Resume, no wake time.
	w := markedCluster(idleWorkspace{Timeout: 30 * time.Minute}, ago(11*time.Minute))
	c, ac, st, _ := idleSetup(w, running, quarkActivity{Busy: true, LastActivity: idleNow.Unix()}, nil)
	ac.sigterm = idleNow
	c.check(context.Background(), w, bedrockActivity{}, idleNow)
	if !slices.Equal(ac.calls, []string{"suspend"}) || len(st.calls) != 0 {
		t.Fatalf("eviction: actor %v, store %v", ac.calls, st.calls)
	}
}
