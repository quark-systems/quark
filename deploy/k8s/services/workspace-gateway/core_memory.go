package main

// How much memory one Cluster's core has, for Quark Cloud's instance admin. The template says for everyone
// (template-quark-core.yaml); a core that needs more has CLUSTER#<dp> core_memory_gib in the users table, and runs from
// a copy of the template with that much. Substrate's templates never change once made, so the copy has the size in its
// name (workspace-quark-core-v7-m32g), and every upgrade makes it again from the template of that release.
//
//	PUT /_clusters/<dp>/memory  {"gib": 32}, 0 for the template's own: 202. The core is moved as an upgrade moves it: a
//	                            running one is saved, stopped and started again, a crashed one starts from its last
//	                            snapshot, a sleeping one has the memory at its next wake. 409 busy during an upgrade.

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
	ateapi "go.ate.dev/substrate/api/ateapi/v1"
)

// sized gives tmpl gib GiB of memory, and a name of its own for it. 0, or no more than it has: left as it is.
func sized(tmpl *ateapi.ActorTemplate, gib int64) {
	limits := tmpl.GetResources().GetLimits()
	if limits == nil || gib<<30 <= limits.GetMemoryBytes() {
		return
	}
	limits.MemoryBytes = gib << 30
	tmpl.Metadata.Name += fmt.Sprintf("-m%dg", gib)
}

// sizedUpgrader is what a core's memory needs of the provisioner.
type sizedUpgrader interface {
	Template(persona string, gib int64) (name string, defaultGiB int64, err error)
	UpgradeSized(ctx context.Context, ref actorRef, persona string, opts egressOptions, gib int64, step func(string)) error
}

type coreMemoryStore interface {
	CoreMemory(ctx context.Context, dp string) (gib int64, err error) // 0: the template's
	SetCoreMemory(ctx context.Context, dp string, gib int64) error
}

// coreMemory is what Quark Cloud shows of it.
type coreMemory struct {
	GiB     int64 `json:"gib"`
	Default int64 `json:"default_gib"`
	Max     int64 `json:"max_gib"`
}

// coreTemplateState says whether a core runs the template it belongs on, the newest image with the memory set for it,
// and that memory (nil: this gateway can't set it). ok is false when that can't be told.
func (c *clusters) coreTemplateState(ctx context.Context, dp string, a *ateapi.Actor) (current bool, memory *coreMemory, ok bool) {
	up, can := c.g.upgrader.(sizedUpgrader)
	if !can {
		return false, nil, false
	}
	var gib int64
	if c.memory != nil {
		var err error
		if gib, err = c.memory.CoreMemory(ctx, dp); err != nil {
			slog.Warn("core memory", "dp", dp, "err", err)
			return false, nil, false
		}
	}
	want, def, err := up.Template(coreTemplate, gib)
	if err != nil {
		return false, nil, false
	}
	if c.memory != nil && c.maxGiB > def {
		memory = &coreMemory{GiB: max(gib, def), Default: def, Max: c.maxGiB}
	}
	return a.GetActorTemplate().GetName() == want, memory, true
}

// moveToTemplate upgrades one of a Cluster's actors, its core with the memory set for it.
func (c *clusters) moveToTemplate(ctx context.Context, dp string, ref actorRef, persona string, opts egressOptions) error {
	if up, can := c.g.upgrader.(sizedUpgrader); can && persona == coreTemplate && c.memory != nil {
		gib, err := c.memory.CoreMemory(ctx, dp)
		if err != nil {
			return fmt.Errorf("its memory: %w", err) // rather than move it to less
		}
		return up.UpgradeSized(ctx, ref, persona, opts, gib, func(string) {})
	}
	return c.g.upgrader.Upgrade(ctx, ref, persona, opts, func(string) {})
}

func (c *clusters) setMemory(w http.ResponseWriter, r *http.Request, dp string) {
	if r.Method != http.MethodPut {
		clusterError(w, http.StatusMethodNotAllowed, "method", "PUT")
		return
	}
	up, can := c.g.upgrader.(sizedUpgrader)
	if !can || c.memory == nil || c.g.waker == nil {
		clusterError(w, http.StatusNotImplemented, "not_supported", "this Quark Cluster can't change a runtime's memory")
		return
	}
	var body struct {
		GiB *int64 `json:"gib"`
	}
	if err := json.NewDecoder(io.LimitReader(r.Body, 1024)).Decode(&body); err != nil || body.GiB == nil {
		clusterError(w, http.StatusBadRequest, "bad_request", "expected {\"gib\": ...}")
		return
	}
	gib := *body.GiB
	_, def, err := up.Template(coreTemplate, 0)
	if err != nil {
		clusterError(w, http.StatusBadGateway, "unavailable", err.Error())
		return
	}
	if gib == def {
		gib = 0 // follows the template when a release changes it
	}
	if gib != 0 && (gib < def || gib > c.maxGiB) {
		clusterError(w, http.StatusBadRequest, "bad_request", fmt.Sprintf("memory is %d to %d GiB", def, c.maxGiB))
		return
	}
	ref := clusterRef(dp)
	state, err := c.g.waker.ActorState(r.Context(), ref)
	if err != nil {
		clusterError(w, http.StatusNotFound, "not_found", "no such Cluster")
		return
	}
	opts, err := c.coreEgress(r.Context(), dp)
	if err != nil {
		clusterError(w, http.StatusBadGateway, "unavailable", err.Error())
		return
	}
	if !c.beginUpgrade(dp) {
		clusterError(w, http.StatusConflict, "busy", "it is being upgraded; try again in a few minutes")
		return
	}
	if err := c.memory.SetCoreMemory(r.Context(), dp, gib); err != nil {
		c.endUpgrade(dp)
		clusterError(w, http.StatusBadGateway, "unavailable", err.Error())
		return
	}
	asleep := state == ateapi.ActorState_ACTOR_STATE_SUSPENDED || state == ateapi.ActorState_ACTOR_STATE_SUSPENDING
	base := context.WithoutCancel(r.Context())
	go func() {
		defer c.endUpgrade(dp)
		ctx, cancel := context.WithTimeout(base, upgradeTimeout)
		defer cancel()
		err := c.moveToTemplate(ctx, dp, ref, coreTemplate, opts)
		c.g.forgetRunning(ref)
		if err == nil && !asleep {
			if err = c.g.waker.Resume(ctx, ref); err == nil {
				push := func(ctx context.Context, dp string) error { return c.pushSettings(ctx, dp, "") }
				err = handSettings(ctx, dp, push, 5*time.Second)
			}
		}
		if err != nil {
			slog.Error("core memory", "dp", dp, "gib", gib, "err", err)
			return
		}
		slog.Info("core memory", "dp", dp, "gib", gib)
	}()
	w.WriteHeader(http.StatusAccepted)
}

type coreMemoryDDB interface {
	GetItem(context.Context, *dynamodb.GetItemInput, ...func(*dynamodb.Options)) (*dynamodb.GetItemOutput, error)
	UpdateItem(context.Context, *dynamodb.UpdateItemInput, ...func(*dynamodb.Options)) (*dynamodb.UpdateItemOutput, error)
}

type ddbCoreMemory struct {
	ddb   coreMemoryDDB
	table string
}

func (d *ddbCoreMemory) CoreMemory(ctx context.Context, dp string) (int64, error) {
	out, err := d.ddb.GetItem(ctx, &dynamodb.GetItemInput{TableName: &d.table, Key: key("CLUSTER#" + dp), ConsistentRead: aws.Bool(true)})
	if err != nil {
		return 0, err
	}
	return num(out.Item, "core_memory_gib"), nil
}

func (d *ddbCoreMemory) SetCoreMemory(ctx context.Context, dp string, gib int64) error {
	in := &dynamodb.UpdateItemInput{TableName: &d.table, Key: key("CLUSTER#" + dp), ConditionExpression: aws.String("attribute_exists(pk)"),
		UpdateExpression: aws.String("REMOVE core_memory_gib")}
	if gib > 0 {
		in.UpdateExpression = aws.String("SET core_memory_gib = :g")
		in.ExpressionAttributeValues = map[string]types.AttributeValue{":g": n(gib)}
	}
	_, err := d.ddb.UpdateItem(ctx, in)
	return err
}
