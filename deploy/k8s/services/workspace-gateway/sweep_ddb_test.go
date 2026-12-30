package main

import (
	"context"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
)

func TestSweepStoreMarkedEntryAndSwept(t *testing.T) {
	d := newStrictDDB()
	seedKeysEntry(d, "dp_abc")
	seedKeysEntry(d, "dp_def")
	d.items["CLUSTER#dp_abc"]["deleting_at"] = n(100)
	d.items["CLUSTER#dp_abc"]["deleted_at"] = n(200)
	d.items["CLUSTER#dp_def"]["deleting_at"] = n(100)
	seedKeysEntry(d, "dp_bad-id")
	d.items["CLUSTER#dp_bad-id"]["deleting_at"] = n(100)
	d.items["CLUSTER#dp_swept"] = map[string]types.AttributeValue{
		"pk": s("CLUSTER#dp_swept"), "deleting_at": n(100), "deleted_at": n(200), "swept_at": n(300)}
	now := time.Unix(1000, 0)
	store := &ddbIdleStore{ddb: d, users: "users", leaseKey: sweepLeaseKey, now: func() time.Time { return now }}

	cands, more, err := store.MarkedClusters(context.Background())
	if err != nil || more {
		t.Fatalf("marked: more=%v err=%v", more, err)
	}
	if len(cands) != 2 {
		t.Fatalf("candidates %+v", cands)
	}
	for _, c := range cands {
		if c.dp == "dp_abc" && (!c.entry.deletingAt.Equal(time.Unix(100, 0)) || !c.entry.deletedAt.Equal(time.Unix(200, 0)) || c.entry.sweptAt.IsZero() == false) {
			t.Fatalf("candidate %+v", c)
		}
	}
	e, err := store.SweepEntry(context.Background(), "dp_abc")
	if err != nil || !e.exists || !e.marked || !e.deletedAt.Equal(time.Unix(200, 0)) {
		t.Fatalf("entry %+v %v", e, err)
	}
	if _, err := store.SweepEntry(context.Background(), "dp_missing"); err != nil {
		t.Fatal(err)
	} else if e2, _ := store.SweepEntry(context.Background(), "dp_missing"); e2.exists || e2.marked {
		t.Fatalf("missing entry %+v", e2)
	}
	if err := store.MarkSwept(context.Background(), "dp_abc", now); err != nil {
		t.Fatal(err)
	}
	if v, ok := d.items["CLUSTER#dp_abc"]["swept_at"].(*types.AttributeValueMemberN); !ok || v.Value != "1000" {
		t.Fatalf("swept_at %v", d.items["CLUSTER#dp_abc"]["swept_at"])
	}
	// A live entry cannot be swept.
	if err := store.MarkSwept(context.Background(), "dp_def", now); err != nil {
		t.Fatal(err)
	}
	if _, ok := d.items["CLUSTER#dp_def"]["swept_at"]; ok {
		t.Fatal("live entry was marked swept")
	}
}

func TestCountOrphansCountsOnlyClustersWithNoEntry(t *testing.T) {
	f := &fakeSecretDDB{pageSize: 100, items: map[string]map[string]types.AttributeValue{
		"PSECRETS#dp_gone#prj_1":  {"pk": s("PSECRETS#dp_gone#prj_1"), "ct_sec_x": s("sealed")},
		"PSECRETS#dp_gone#prj_2":  {"pk": s("PSECRETS#dp_gone#prj_2"), "ct_sec_x": s("sealed")},
		"PSECRETS#dp_here#prj_1":  {"pk": s("PSECRETS#dp_here#prj_1"), "ct_sec_x": s("sealed")},
		"CLUSTER#dp_here":         {"pk": s("CLUSTER#dp_here")},
		"PSECRETS#not-a-dp#prj_1": {"pk": s("PSECRETS#not-a-dp#prj_1")},
	}}
	a := &awsProjectSecrets{ddb: f, table: "users"}
	counts, err := a.CountOrphans(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if len(counts) != 1 || counts["dp_gone"] != 2 {
		t.Fatalf("orphans %+v", counts)
	}
	if _, ok := f.items["PSECRETS#dp_gone#prj_1"]; !ok {
		t.Fatal("CountOrphans deleted something")
	}
}
