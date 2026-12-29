package main

import (
	"context"
	"errors"
	"fmt"
	"regexp"
	"strings"
	"testing"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
)

// strictDDB is a DynamoDB in memory that validates UpdateItem the way the real
// one does: placeholder names only letters, digits and _ after # (and the
// same for values after :), every defined name and value must be used, and a
// path may not appear in two clauses.
type strictDDB struct {
	items     map[string]map[string]types.AttributeValue
	updates   int
	failOn    int // 1-based UpdateItem call to fail once; 0: never
	updateErr error
}

func newStrictDDB() *strictDDB {
	return &strictDDB{items: map[string]map[string]types.AttributeValue{}}
}

var (
	placeholderName  = regexp.MustCompile(`^#[A-Za-z0-9_]+$`)
	placeholderValue = regexp.MustCompile(`^:[A-Za-z0-9_]+$`)
)

// splitTopLevel splits on ", " outside parentheses.
func splitTopLevel(s string) []string {
	var out []string
	depth, start := 0, 0
	for i := 0; i < len(s); i++ {
		switch s[i] {
		case '(':
			depth++
		case ')':
			depth--
		case ',':
			if depth == 0 {
				out = append(out, strings.TrimSpace(s[start:i]))
				start = i + 1
			}
		}
	}
	return append(out, strings.TrimSpace(s[start:]))
}

func (d *strictDDB) GetItem(_ context.Context, in *dynamodb.GetItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.GetItemOutput, error) {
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

func (d *strictDDB) PutItem(_ context.Context, in *dynamodb.PutItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.PutItemOutput, error) {
	k, _ := in.Item["pk"].(*types.AttributeValueMemberS)
	if aws.ToString(in.ConditionExpression) == "attribute_not_exists(pk)" {
		if _, ok := d.items[k.Value]; ok {
			return nil, &types.ConditionalCheckFailedException{}
		}
	}
	d.items[k.Value] = in.Item
	return &dynamodb.PutItemOutput{}, nil
}

func (d *strictDDB) Scan(_ context.Context, in *dynamodb.ScanInput, _ ...func(*dynamodb.Options)) (*dynamodb.ScanOutput, error) {
	// Honours the shapes this package scans with: begins_with(pk, :p) and
	// attribute_exists(<attr>) filters, and a ", " projection.
	prefix := ""
	var mustHave, mustNotHave []string
	if in.FilterExpression != nil {
		fe := aws.ToString(in.FilterExpression)
		if strings.Contains(fe, "begins_with(pk,") {
			for _, v := range in.ExpressionAttributeValues {
				if sv, ok := v.(*types.AttributeValueMemberS); ok {
					prefix = sv.Value
				}
			}
		}
		for _, part := range strings.Split(fe, " AND ") {
			if attr, ok := strings.CutPrefix(strings.TrimSpace(part), "attribute_exists("); ok {
				mustHave = append(mustHave, strings.TrimSuffix(attr, ")"))
			}
			if attr, ok := strings.CutPrefix(strings.TrimSpace(part), "attribute_not_exists("); ok {
				mustNotHave = append(mustNotHave, strings.TrimSuffix(attr, ")"))
			}
		}
	}
	out := &dynamodb.ScanOutput{}
	for _, it := range d.items {
		if prefix != "" && !strings.HasPrefix(str(it, "pk"), prefix) {
			continue
		}
		skip := false
		for _, attr := range mustHave {
			if _, ok := it[attr]; !ok {
				skip = true
			}
		}
		for _, attr := range mustNotHave {
			if _, ok := it[attr]; ok {
				skip = true
			}
		}
		if skip {
			continue
		}
		if in.ProjectionExpression == nil {
			out.Items = append(out.Items, it)
			continue
		}
		proj := map[string]types.AttributeValue{}
		for _, attr := range strings.Split(aws.ToString(in.ProjectionExpression), ", ") {
			if v, ok := it[attr]; ok {
				proj[attr] = v
			}
		}
		out.Items = append(out.Items, proj)
	}
	return out, nil
}

func (d *strictDDB) BatchGetItem(_ context.Context, _ *dynamodb.BatchGetItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.BatchGetItemOutput, error) {
	return &dynamodb.BatchGetItemOutput{}, nil
}

func (d *strictDDB) DeleteItem(_ context.Context, in *dynamodb.DeleteItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.DeleteItemOutput, error) {
	k, _ := in.Key["pk"].(*types.AttributeValueMemberS)
	delete(d.items, k.Value)
	return &dynamodb.DeleteItemOutput{}, nil
}

func (d *strictDDB) UpdateItem(_ context.Context, in *dynamodb.UpdateItemInput, _ ...func(*dynamodb.Options)) (*dynamodb.UpdateItemOutput, error) {
	d.updates++
	if d.failOn == d.updates {
		d.failOn = 0
		return nil, d.updateErr
	}
	if in.ExpressionAttributeNames != nil && len(in.ExpressionAttributeNames) == 0 {
		return nil, errors.New("ExpressionAttributeNames must not be empty")
	}
	if in.ExpressionAttributeValues != nil && len(in.ExpressionAttributeValues) == 0 {
		return nil, errors.New("ExpressionAttributeValues must not be empty")
	}
	names, vals := in.ExpressionAttributeNames, in.ExpressionAttributeValues
	for name := range names {
		if !placeholderName.MatchString(name) {
			return nil, fmt.Errorf("invalid placeholder name %q", name)
		}
	}
	for name := range vals {
		if !placeholderValue.MatchString(name) {
			return nil, fmt.Errorf("invalid placeholder value %q", name)
		}
	}
	resolve := func(tok string) (string, error) {
		if strings.HasPrefix(tok, "#") {
			attr, ok := names[tok]
			if !ok {
				return "", fmt.Errorf("undefined placeholder %q", tok)
			}
			return attr, nil
		}
		return tok, nil
	}
	usedNames, usedVals := map[string]bool{}, map[string]bool{}
	// Parse SET and REMOVE clauses.
	type setAssign struct {
		attr, val string
		keep      bool // if_not_exists: keep an existing value
	}
	var sets []setAssign // resolved attribute, value placeholder
	var removes []string // resolved attributes
	rest := aws.ToString(in.UpdateExpression)
	for _, clause := range strings.FieldsFunc(rest, func(r rune) bool { return r == ' ' }) {
		_ = clause
	}
	// Split on " SET " and " REMOVE " (expressions here hold no other spaces).
	parts := strings.Fields(rest)
	// Reassemble clause by clause: SET assignments, then REMOVE names.
	var clause string
	apply := func() error {
		if clause == "" {
			return nil
		}
		if strings.HasPrefix(clause, "SET ") {
			for _, a := range splitTopLevel(clause[4:]) {
				lhs, rhs, ok := strings.Cut(a, " = ")
				if !ok {
					return fmt.Errorf("bad SET %q", a)
				}
				attr, err := resolve(lhs)
				if err != nil {
					return err
				}
				usedNames[lhs] = strings.HasPrefix(lhs, "#")
				if strings.HasPrefix(rhs, "if_not_exists(") {
					inner, ok := strings.CutPrefix(strings.TrimSuffix(rhs, ")"), "if_not_exists(")
					if !ok {
						return fmt.Errorf("bad if_not_exists %q", rhs)
					}
					ia, iv, ok := strings.Cut(inner, ", ")
					if !ok {
						return fmt.Errorf("bad if_not_exists %q", rhs)
					}
					ia, err := resolve(ia)
					if err != nil {
						return err
					}
					if ia != attr {
						return fmt.Errorf("if_not_exists on %q, not %q", ia, attr)
					}
					sets = append(sets, setAssign{attr, iv, true})
					usedVals[iv] = true
				} else {
					sets = append(sets, setAssign{attr, rhs, false})
					usedVals[rhs] = true
				}
			}
		} else if strings.HasPrefix(clause, "REMOVE ") {
			for _, tok := range strings.Split(clause[7:], ", ") {
				attr, err := resolve(tok)
				if err != nil {
					return err
				}
				usedNames[tok] = strings.HasPrefix(tok, "#")
				removes = append(removes, attr)
			}
		} else {
			return fmt.Errorf("unknown clause %q", clause)
		}
		clause = ""
		return nil
	}
	for _, tok := range parts {
		if tok == "SET" || tok == "REMOVE" {
			if err := apply(); err != nil {
				return nil, err
			}
			clause = tok
			continue
		}
		if clause == "" {
			return nil, fmt.Errorf("expression starts with %q", tok)
		}
		clause += " " + tok
	}
	if err := apply(); err != nil {
		return nil, err
	}
	for name := range names {
		if !usedNames[name] {
			return nil, fmt.Errorf("unused placeholder name %q", name)
		}
	}
	for name := range vals {
		if !usedVals[name] {
			return nil, fmt.Errorf("unused placeholder value %q", name)
		}
	}
	seen := map[string]bool{}
	for _, s := range sets {
		if seen[s.attr] {
			return nil, fmt.Errorf("path %q in two SET clauses", s.attr)
		}
		seen[s.attr] = true
	}
	for _, r := range removes {
		if seen[r] {
			return nil, fmt.Errorf("path %q in SET and REMOVE", r)
		}
		seen[r] = true
	}
	k, _ := in.Key["pk"].(*types.AttributeValueMemberS)
	it, ok := d.items[k.Value]
	if !ok {
		// UpdateItem on a missing item creates it, key included.
		it = map[string]types.AttributeValue{"pk": &types.AttributeValueMemberS{Value: k.Value}}
	}
	if aws.ToString(in.ConditionExpression) != "" {
		if !condOK(it, aws.ToString(in.ConditionExpression), names) {
			return nil, &types.ConditionalCheckFailedException{}
		}
	}
	// Apply on a copy, then store.
	next := map[string]types.AttributeValue{}
	for a, v := range it {
		next[a] = v
	}
	for _, s := range sets {
		v, ok := vals[s.val]
		if !ok {
			return nil, fmt.Errorf("undefined value %q", s.val)
		}
		if _, exists := next[s.attr]; !exists || !s.keep {
			next[s.attr] = v
		}
	}
	for _, r := range removes {
		delete(next, r)
	}
	if !ok {
		d.items[k.Value] = next
	} else {
		// An update of a missing item with no condition makes it; with a
		// condition the check above already refused, so this is unreachable.
		d.items[k.Value] = next
	}
	return &dynamodb.UpdateItemOutput{}, nil
}

func seedKeysEntry(d *strictDDB, dp string) {
	d.items["CLUSTER#"+dp] = map[string]types.AttributeValue{
		"pk":              &types.AttributeValueMemberS{Value: "CLUSTER#" + dp},
		"key_ct":          &types.AttributeValueMemberB{Value: []byte("sealed-key")},
		"org":             &types.AttributeValueMemberS{Value: "org_1"},
		"owner":           &types.AttributeValueMemberS{Value: "usr_1"},
		"secret_policy":   &types.AttributeValueMemberS{Value: `{"allowed":true}`},
		"machine_build-1": &types.AttributeValueMemberS{Value: "prj_1"},
	}
}

func keysStore(d *strictDDB) *awsClusterKeys {
	return &awsClusterKeys{ddb: d, kms: fakeSecretKMS{}, table: "users", keyID: "alias/k"}
}

func TestTombstoneRemovesEverythingButTheEntry(t *testing.T) {
	d := newStrictDDB()
	seedKeysEntry(d, "dp_abc")
	st := keysStore(d)
	if err := st.Tombstone(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	it := d.items["CLUSTER#dp_abc"]
	if len(it) != 3 {
		t.Fatalf("tombstone kept %v", it)
	}
	if _, ok := it["deleting_at"].(*types.AttributeValueMemberN); !ok {
		t.Fatalf("no deleting_at: %v", it)
	}
	if _, ok := it["deleted_at"].(*types.AttributeValueMemberN); !ok {
		t.Fatalf("no deleted_at: %v", it)
	}
	if err := st.Tombstone(context.Background(), "dp_abc"); err != nil {
		t.Fatalf("second tombstone: %v", err)
	}
	it = d.items["CLUSTER#dp_abc"]
	if len(it) != 3 {
		t.Fatalf("second tombstone kept %v", it)
	}
	if err := st.SaveKey(context.Background(), "dp_abc", make([]byte, 32)); err == nil {
		t.Fatal("SaveKey after a tombstone was accepted")
	}
}

func TestTombstoneKeepsTheFirstTimes(t *testing.T) {
	d := newStrictDDB()
	seedKeysEntry(d, "dp_abc")
	st := keysStore(d)
	if err := st.MarkDeleting(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	first := d.items["CLUSTER#dp_abc"]["deleting_at"].(*types.AttributeValueMemberN).Value
	if err := st.MarkDeleting(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	if got := d.items["CLUSTER#dp_abc"]["deleting_at"].(*types.AttributeValueMemberN).Value; got != first {
		t.Fatalf("second mark replaced %s with %s", first, got)
	}
	if err := st.Tombstone(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	deleted := d.items["CLUSTER#dp_abc"]["deleted_at"].(*types.AttributeValueMemberN).Value
	if err := st.Tombstone(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	if got := d.items["CLUSTER#dp_abc"]["deleted_at"].(*types.AttributeValueMemberN).Value; got != deleted {
		t.Fatalf("second tombstone replaced deleted_at %s with %s", deleted, got)
	}
	if got := d.items["CLUSTER#dp_abc"]["deleting_at"].(*types.AttributeValueMemberN).Value; got != first {
		t.Fatalf("tombstone replaced deleting_at %s with %s", first, got)
	}
}

func TestMarkDeletingWithoutAnEntryMakesOne(t *testing.T) {
	d := newStrictDDB()
	st := keysStore(d)
	if err := st.MarkDeleting(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	// A bare marked entry, so a racing provision is refused rather than
	// making a key and a core nobody knows of.
	it := d.items["CLUSTER#dp_abc"]
	if len(it) != 2 {
		t.Fatalf("bare entry kept %v", it)
	}
	if _, ok := it["deleting_at"].(*types.AttributeValueMemberN); !ok {
		t.Fatalf("no deleting_at: %v", it)
	}
	if exists, marked, err := st.Entry(context.Background(), "dp_abc"); err != nil || !exists || !marked {
		t.Fatalf("entry: %v %v %v", exists, marked, err)
	}
	if err := st.SaveKey(context.Background(), "dp_abc", make([]byte, 32)); err == nil {
		t.Fatal("SaveKey accepted over a mark")
	}
	if err := st.Tombstone(context.Background(), "dp_new"); err != nil {
		t.Fatal(err)
	}
	if _, ok := d.items["CLUSTER#dp_new"]; ok {
		t.Fatal("a tombstone was made for a Cluster that never had an entry")
	}
}

func TestEntryInAllStates(t *testing.T) {
	d := newStrictDDB()
	st := keysStore(d)
	if e, m, err := st.Entry(context.Background(), "dp_abc"); err != nil || e || m {
		t.Fatalf("missing: %v %v %v", e, m, err)
	}
	seedKeysEntry(d, "dp_abc")
	if e, m, err := st.Entry(context.Background(), "dp_abc"); err != nil || !e || m {
		t.Fatalf("live: %v %v %v", e, m, err)
	}
	if err := st.MarkDeleting(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	if e, m, err := st.Entry(context.Background(), "dp_abc"); err != nil || !e || !m {
		t.Fatalf("marked: %v %v %v", e, m, err)
	}
	if err := st.Tombstone(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	if e, m, err := st.Entry(context.Background(), "dp_abc"); err != nil || !e || !m {
		t.Fatalf("tombstone: %v %v %v", e, m, err)
	}
}

func TestStrictDDBRefusesBadUpdates(t *testing.T) {
	d := newStrictDDB()
	seedKeysEntry(d, "dp_abc")
	key := map[string]types.AttributeValue{"pk": &types.AttributeValueMemberS{Value: "CLUSTER#dp_abc"}}
	bad := []struct {
		name, expr string
		names      map[string]string
		vals       map[string]types.AttributeValue
	}{
		{"dash placeholder", "REMOVE #machine_build-1", map[string]string{"#machine_build-1": "machine_build-1"}, nil},
		{"unused name", "SET #x = :v", map[string]string{"#x": "org", "#y": "owner"}, map[string]types.AttributeValue{":v": &types.AttributeValueMemberS{Value: "z"}}},
		{"unused value", "SET #x = :v", map[string]string{"#x": "org"}, map[string]types.AttributeValue{":v": &types.AttributeValueMemberS{Value: "z"}, ":w": &types.AttributeValueMemberS{Value: "y"}}},
		{"same path twice", "SET #x = :v REMOVE #x", map[string]string{"#x": "org"}, map[string]types.AttributeValue{":v": &types.AttributeValueMemberS{Value: "z"}}},
	}
	for _, tc := range bad {
		_, err := d.UpdateItem(context.Background(), &dynamodb.UpdateItemInput{TableName: aws.String("users"), Key: key,
			UpdateExpression: aws.String(tc.expr), ExpressionAttributeNames: tc.names, ExpressionAttributeValues: tc.vals})
		if err == nil {
			t.Errorf("%s accepted", tc.name)
		}
	}
}

func TestTombstoneWithManyPins(t *testing.T) {
	d := newStrictDDB()
	seedKeysEntry(d, "dp_abc")
	for i := range 250 {
		d.items["CLUSTER#dp_abc"][fmt.Sprintf("machine_host-%d", i)] = &types.AttributeValueMemberS{Value: "prj_1"}
	}
	if err := keysStore(d).Tombstone(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	if got := len(d.items["CLUSTER#dp_abc"]); got != 3 {
		t.Fatalf("tombstone kept %d attributes", got)
	}
}

func TestTombstoneInterruptedBetweenBatches(t *testing.T) {
	d := newStrictDDB()
	seedKeysEntry(d, "dp_abc")
	for i := range 150 {
		d.items["CLUSTER#dp_abc"][fmt.Sprintf("machine_host-%d", i)] = &types.AttributeValueMemberS{Value: "prj_1"}
	}
	d.failOn, d.updateErr = 2, errors.New("second update failed")
	st := keysStore(d)
	if err := st.Tombstone(context.Background(), "dp_abc"); err == nil {
		t.Fatal("interrupted tombstone reported success")
	}
	it := d.items["CLUSTER#dp_abc"]
	if _, ok := it["deleted_at"]; ok {
		t.Fatal("deleted_at set before every attribute was removed")
	}
	if _, ok := it["key_ct"]; ok {
		t.Fatal("key_ct survived the first batch")
	}
	if err := st.Tombstone(context.Background(), "dp_abc"); err != nil {
		t.Fatal(err)
	}
	if got := len(d.items["CLUSTER#dp_abc"]); got != 3 {
		t.Fatalf("next DELETE kept %d attributes", got)
	}
}
