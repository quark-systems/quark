package main

import (
	"context"
	"errors"
	"fmt"
	"sort"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
)

// pagedSweepDDB is a DynamoDB in memory that pages by evaluated keys:
// each Scan reads at most pageSize keys from ExclusiveStartKey (or the
// beginning), applies the MarkedClusters filter, and sets
// LastEvaluatedKey while keys remain.
type pagedSweepDDB struct {
	mu          sync.Mutex
	items       map[string]map[string]types.AttributeValue
	pageSize    int
	scanCalls   int
	failScanOn  int    // scan call number (1-based) to fail once; 0: never
	failStartOn string // pk of an ExclusiveStartKey that fails once; "" never
}

func (d *pagedSweepDDB) GetItem(_ context.Context, in *dynamodb.GetItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.GetItemOutput, error) {
	d.mu.Lock()
	defer d.mu.Unlock()
	k, _ := in.Key["pk"].(*types.AttributeValueMemberS)
	out := &dynamodb.GetItemOutput{Item: map[string]types.AttributeValue{}}
	it, ok := d.items[k.Value]
	if !ok {
		return out, nil
	}
	if in.ProjectionExpression == nil {
		out.Item = it
		return out, nil
	}
	for _, attr := range strings.Split(aws.ToString(in.ProjectionExpression), ", ") {
		if v, ok := it[attr]; ok {
			out.Item[attr] = v
		}
	}
	return out, nil
}

func (d *pagedSweepDDB) Scan(_ context.Context, in *dynamodb.ScanInput, _ ...func(*dynamodb.Options)) (*dynamodb.ScanOutput, error) {
	d.mu.Lock()
	defer d.mu.Unlock()
	d.scanCalls++
	if d.failScanOn == d.scanCalls {
		d.failScanOn = 0
		return nil, errors.New("scan failed")
	}
	if d.failStartOn != "" && len(in.ExclusiveStartKey) > 0 {
		if k, ok := in.ExclusiveStartKey["pk"].(*types.AttributeValueMemberS); ok && k.Value == d.failStartOn {
			d.failStartOn = ""
			return nil, errors.New("scan refused the start key")
		}
	}
	var keys []string
	for k := range d.items {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	start := 0
	if len(in.ExclusiveStartKey) > 0 {
		if k, ok := in.ExclusiveStartKey["pk"].(*types.AttributeValueMemberS); ok {
			start = sort.SearchStrings(keys, k.Value) // first key after k.Value if present
			if start < len(keys) && keys[start] == k.Value {
				start++
			}
		}
	}
	end := min(len(keys), start+d.pageSize)
	out := &dynamodb.ScanOutput{}
	for _, k := range keys[start:end] {
		it := d.items[k]
		if !strings.HasPrefix(str(it, "pk"), "CLUSTER#") {
			continue
		}
		if _, ok := it["deleting_at"]; !ok {
			continue
		}
		if _, ok := it["swept_at"]; ok {
			continue
		}
		proj := map[string]types.AttributeValue{}
		if in.ProjectionExpression != nil {
			for _, attr := range strings.Split(aws.ToString(in.ProjectionExpression), ", ") {
				if v, ok := it[attr]; ok {
					proj[attr] = v
				}
			}
		} else {
			proj = it
		}
		out.Items = append(out.Items, proj)
	}
	if end < len(keys) {
		out.LastEvaluatedKey = map[string]types.AttributeValue{"pk": &types.AttributeValueMemberS{Value: keys[end-1]}}
	}
	return out, nil
}

func (d *pagedSweepDDB) PutItem(_ context.Context, in *dynamodb.PutItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.PutItemOutput, error) {
	d.mu.Lock()
	defer d.mu.Unlock()
	k, _ := in.Item["pk"].(*types.AttributeValueMemberS)
	d.items[k.Value] = in.Item
	return &dynamodb.PutItemOutput{}, nil
}

func (d *pagedSweepDDB) UpdateItem(_ context.Context, in *dynamodb.UpdateItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.UpdateItemOutput, error) {
	d.mu.Lock()
	defer d.mu.Unlock()
	k, _ := in.Key["pk"].(*types.AttributeValueMemberS)
	it, ok := d.items[k.Value]
	if !ok {
		return nil, &types.ConditionalCheckFailedException{}
	}
	if strings.Contains(aws.ToString(in.ConditionExpression), "attribute_exists(deleted_at)") {
		if _, ok := it["deleted_at"]; !ok {
			return nil, &types.ConditionalCheckFailedException{}
		}
	}
	if v, ok := in.ExpressionAttributeValues[":t"].(*types.AttributeValueMemberN); ok {
		if _, ok := it["swept_at"]; !ok {
			it["swept_at"] = v
		}
	}
	return &dynamodb.UpdateItemOutput{}, nil
}

func (d *pagedSweepDDB) BatchGetItem(_ context.Context, _ *dynamodb.BatchGetItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.BatchGetItemOutput, error) {
	return &dynamodb.BatchGetItemOutput{}, nil
}

func pagingStore(d *pagedSweepDDB, now time.Time) *ddbIdleStore {
	return &ddbIdleStore{ddb: d, users: "users", leaseKey: sweepLeaseKey, now: func() time.Time { return now }}
}

func markedItem(dp string, at int64) map[string]types.AttributeValue {
	return map[string]types.AttributeValue{"pk": s("CLUSTER#" + dp), "deleting_at": n(at)}
}

// A marked Cluster past the first round's page limit is finished on the
// second round, through the real sweep over the real store.
func TestSweepFinishesMarkedClusterPastOneRound(t *testing.T) {
	f, _, _, _, _, _, now := sweepFixture(t)
	base := time.Unix(1_800_000_000, 0)
	d := &pagedSweepDDB{pageSize: 1, items: map[string]map[string]types.AttributeValue{}}
	for i := range 20 {
		pk := fmt.Sprintf("AAA#%02d", i)
		d.items[pk] = map[string]types.AttributeValue{"pk": s(pk)}
	}
	d.items["CLUSTER#dp_abc"] = markedItem("dp_abc", base.Unix())
	sw := newClusterSweep(f.c, pagingStore(d, *now), "gw-1")
	sw.now = func() time.Time { return *now }
	sw.minAge, sw.tombAge, sw.baseWait, sw.maxWait = 10*time.Minute, 24*time.Hour, time.Minute, time.Hour
	log := &sweepLog{}
	sw.logf = log.add

	sw.tick(context.Background())
	if containsRef(f.prov.deleted, clusterRef("dp_abc")) {
		t.Fatal("finished before the second round")
	}
	if !strings.Contains(log.joined(), "larger than one round") {
		t.Fatalf("no oversized line: %s", log.joined())
	}
	sw.tick(context.Background())
	if keyOf(t, f, "dp_abc") != nil {
		t.Fatalf("not finished after the second round: deleted=%v logs=%s", f.prov.deleted, log.joined())
	}
}

// After the end of the table the next round starts at the beginning.
func TestMarkedClustersWrapsToBeginning(t *testing.T) {
	base := time.Unix(1_800_000_000, 0)
	d := &pagedSweepDDB{pageSize: 1, items: map[string]map[string]types.AttributeValue{}}
	for i := range 20 {
		pk := fmt.Sprintf("AAA#%02d", i)
		d.items[pk] = map[string]types.AttributeValue{"pk": s(pk)}
	}
	d.items["CLUSTER#dp_abc"] = markedItem("dp_abc", base.Unix())
	d.items["CLUSTER#dp_def"] = markedItem("dp_def", base.Unix())
	store := pagingStore(d, base.Add(time.Hour))
	cands, more, err := store.MarkedClusters(context.Background())
	if err != nil || !more || len(cands) != 0 {
		t.Fatalf("first round: cands=%v more=%v err=%v", cands, more, err)
	}
	cands, more, err = store.MarkedClusters(context.Background())
	if err != nil || more || len(cands) != 2 {
		t.Fatalf("second round: cands=%v more=%v err=%v", cands, more, err)
	}
	// Marked meanwhile, after a round reached the end: the next round
	// starts at the beginning (fillers only) and the one after finds it.
	d.items["CLUSTER#dp_new"] = markedItem("dp_new", base.Unix())
	cands, more, err = store.MarkedClusters(context.Background())
	if err != nil || !more || len(cands) != 0 {
		t.Fatalf("wrapped first round: cands=%v more=%v err=%v", cands, more, err)
	}
	cands, more, err = store.MarkedClusters(context.Background())
	if err != nil || more || len(cands) != 3 {
		t.Fatalf("wrapped round: cands=%v more=%v err=%v", cands, more, err)
	}
}

// A Scan failing in the middle returns what was found; the next round
// goes on from the last good page.
func TestMarkedClustersMidRoundFailureKeepsFoundAndResumes(t *testing.T) {
	base := time.Unix(1_800_000_000, 0)
	d := &pagedSweepDDB{pageSize: 1, failScanOn: 2, items: map[string]map[string]types.AttributeValue{
		"CLUSTER#dp_abc": markedItem("dp_abc", base.Unix()),
		"CLUSTER#dp_def": markedItem("dp_def", base.Unix()),
		"CLUSTER#dp_ghi": markedItem("dp_ghi", base.Unix()),
	}}
	store := pagingStore(d, base.Add(time.Hour))
	cands, more, err := store.MarkedClusters(context.Background())
	if err == nil || len(cands) != 1 || cands[0].dp != "dp_abc" || more {
		t.Fatalf("partial round: cands=%v more=%v err=%v", cands, more, err)
	}
	cands, more, err = store.MarkedClusters(context.Background())
	if err != nil || more || len(cands) != 2 || cands[0].dp != "dp_def" || cands[1].dp != "dp_ghi" {
		t.Fatalf("resume round: cands=%v more=%v err=%v", cands, more, err)
	}
}

// Through the real sweep: a mid-round failure still finishes what was found.
func TestSweepWorksOnCandidatesFoundBeforeAScanFailure(t *testing.T) {
	f, _, _, _, _, _, now := sweepFixture(t)
	base := time.Unix(1_800_000_000, 0)
	d := &pagedSweepDDB{pageSize: 1, failScanOn: 2, items: map[string]map[string]types.AttributeValue{
		"CLUSTER#dp_abc": markedItem("dp_abc", base.Unix()),
		"CLUSTER#dp_def": markedItem("dp_def", base.Unix()),
	}}
	sw := newClusterSweep(f.c, pagingStore(d, *now), "gw-1")
	sw.now = func() time.Time { return *now }
	sw.minAge, sw.tombAge, sw.baseWait, sw.maxWait = 10*time.Minute, 24*time.Hour, time.Minute, time.Hour
	log := &sweepLog{}
	sw.logf = log.add

	sw.tick(context.Background())
	if keyOf(t, f, "dp_abc") != nil {
		t.Fatalf("found candidate not finished: deleted=%v logs=%s", f.prov.deleted, log.joined())
	}
	if !strings.Contains(log.joined(), "deletion sweep marked clusters") {
		t.Fatalf("scan failure not logged: %s", log.joined())
	}
}

// A kept key the Scan refuses is dropped; the next round starts at the beginning.
func TestMarkedClustersDropsARefusedStartKey(t *testing.T) {
	base := time.Unix(1_800_000_000, 0)
	d := &pagedSweepDDB{pageSize: 1, failScanOn: 2, failStartOn: "AAA#00", items: map[string]map[string]types.AttributeValue{
		"AAA#00":         {"pk": s("AAA#00")},
		"CLUSTER#dp_abc": markedItem("dp_abc", base.Unix()),
		"CLUSTER#dp_def": markedItem("dp_def", base.Unix()),
		"ZZZ#00":         {"pk": s("ZZZ#00")},
	}}
	store := pagingStore(d, base.Add(time.Hour))
	if _, _, err := store.MarkedClusters(context.Background()); err == nil {
		t.Fatal("expected the mid-round failure")
	}
	calls := d.scanCalls
	if _, _, err := store.MarkedClusters(context.Background()); err == nil {
		t.Fatal("expected the refused start key")
	}
	if d.scanCalls != calls+1 {
		t.Fatalf("refused kept key took %d scans, want 1 (it must fail on the first page)", d.scanCalls-calls)
	}
	cands, more, err := store.MarkedClusters(context.Background())
	if err != nil || more || len(cands) != 2 {
		t.Fatalf("round after refused key: cands=%v more=%v err=%v", cands, more, err)
	}
}

// The oversized line comes out once, over several rounds.
func TestSweepLogsOversizedTableOnce(t *testing.T) {
	_, _, _, _, sw, log, _ := sweepFixture(t)
	store := sw.store.(*sweepFakeStore)
	store.more = true
	for range 3 {
		sw.tick(context.Background())
	}
	if got := strings.Count(log.joined(), "larger than one round"); got != 1 {
		t.Fatalf("oversized line count %d: %s", got, log.joined())
	}
}

// A Cluster in its waiting time keeps its wait and count over rounds
// that do not list it, through the real paging store.
func TestSweepKeepsFailWaitOverRoundsThatDoNotListIt(t *testing.T) {
	f, _, _, _, _, _, now := sweepFixture(t)
	base := time.Unix(1_800_000_000, 0)
	d := &pagedSweepDDB{pageSize: 1, items: map[string]map[string]types.AttributeValue{}}
	for i := range 20 {
		pk := fmt.Sprintf("AAA#%02d", i)
		d.items[pk] = map[string]types.AttributeValue{"pk": s(pk)}
	}
	d.items["CLUSTER#dp_abc"] = markedItem("dp_abc", base.Unix())
	f.prov.deleteFail = map[actorRef]error{clusterRef("dp_abc"): errors.New("core delete failed")}
	sw := newClusterSweep(f.c, pagingStore(d, *now), "gw-1")
	sw.now = func() time.Time { return *now }
	sw.minAge, sw.tombAge, sw.baseWait, sw.maxWait = 10*time.Minute, 24*time.Hour, time.Minute, time.Hour
	sw.tick(context.Background()) // first round: only fillers
	sw.tick(context.Background()) // second round: dp_abc fails once
	sw.mu.Lock()
	before, ok := sw.fails["dp_abc"]
	sw.mu.Unlock()
	if !ok || before.tries != 1 {
		t.Fatalf("first failure not recorded: %+v", before)
	}
	beforeWait := *before
	sw.tick(context.Background()) // wrapped round: only fillers again, dp_abc not listed
	sw.mu.Lock()
	after, ok := sw.fails["dp_abc"]
	sw.mu.Unlock()
	if !ok || *after != beforeWait {
		t.Fatalf("wait lost over unlisted round: before %+v after %+v", beforeWait, after)
	}
	// Still inside the wait: listed again, it is not retried.
	beforeDeleted := len(f.prov.deleted)
	sw.tick(context.Background())
	if len(f.prov.deleted) != beforeDeleted {
		t.Fatal("retried before its wait")
	}
}
