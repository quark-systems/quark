package main

// A person's Builder ID sign-in for Kiro at the edge. Quark Cloud runs AWS's device sign-in on its You page (with a
// public client it registers for that sign-in) and hands the tokens and the client here, as the "kiro-sso" person
// agent, then forgets them. This gateway seals them into PERSON#<user> beside the person's keys, like their ChatGPT
// sign-in (person_chatgpt.go); github-credential-provider puts the access token in Authorization on Kiro's hosts for
// every runtime the person owns (egress-rules-person-agent-kiro-sso.yaml) and refreshes it at AWS SSO OIDC with that
// client. The sealed refresh value carries the client: {"refresh_token","client_id","client_secret","region"}.
//
//	kirosso_ct          B  KMS ciphertext of {"access_token","refresh_token"}, context {purpose: kiro-sso-token, person}
//	kirosso_access_exp  N  unix seconds        kirosso_refresh_exp N  unix seconds (AWS gives none: far ahead)
//	kirosso_ver         N  bumped on every token write      kirosso_lease_until N  refresh lease (unix seconds)
//	kirosso_status      S  "ok" | "reauth_required"

import (
	"context"
	"encoding/json"
	"strconv"
	"strings"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
	"github.com/aws/aws-sdk-go-v2/service/kms"
)

const (
	kiroSSOKind    = "kiro-sso"
	kiroSSOAttr    = "kirosso"
	kiroSSOPurpose = "kiro-sso-token"
)

// kiroSSOTokens is a Builder ID sign-in as Quark Cloud hands it over. Refresh is the sealed refresh value: the
// refresh token with the client that refreshes it, as one line of JSON.
type kiroSSOTokens struct {
	Access, Refresh string
	AccessExp       time.Time
}

// parseKiroSSOTokens reads Quark Cloud's {"access_token", "refresh_token", "client_id", "client_secret", "region",
// "expires_in"}. Only a sign-in that can be refreshed: the provider would hand out a dead token otherwise.
func parseKiroSSOTokens(raw string, now time.Time) (kiroSSOTokens, bool) {
	if raw == "" || len(raw) > chatgptTokensMax {
		return kiroSSOTokens{}, false
	}
	var b struct {
		Access       string `json:"access_token"`
		Refresh      string `json:"refresh_token"`
		ClientID     string `json:"client_id"`
		ClientSecret string `json:"client_secret"`
		Region       string `json:"region"`
		ExpiresIn    int64  `json:"expires_in"`
	}
	if json.Unmarshal([]byte(raw), &b) != nil {
		return kiroSSOTokens{}, false
	}
	token := func(s string) bool { return s != "" && len(s) <= 8192 && !strings.ContainsAny(s, " \t\r\n\"") }
	if !token(b.Access) || !token(b.Refresh) || !token(b.ClientID) || !token(b.ClientSecret) || !awsRegion(b.Region) {
		return kiroSSOTokens{}, false
	}
	if b.ExpiresIn <= 0 {
		return kiroSSOTokens{}, false
	}
	refresh, _ := json.Marshal(map[string]string{"refresh_token": b.Refresh, "client_id": b.ClientID,
		"client_secret": b.ClientSecret, "region": b.Region})
	return kiroSSOTokens{Access: b.Access, Refresh: string(refresh), AccessExp: now.Add(time.Duration(b.ExpiresIn) * time.Second)}, true
}

// awsRegion is whether r names an AWS region (it goes in the refresh host name).
func awsRegion(r string) bool {
	if len(r) == 0 || len(r) > 30 || strings.Count(r, "-") < 2 {
		return false
	}
	for _, c := range r {
		if !(c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '-') {
			return false
		}
	}
	return true
}

func (a *awsPersonAgents) SaveKiroSSO(ctx context.Context, person string, t kiroSSOTokens) error {
	pt, _ := json.Marshal(map[string]string{"access_token": t.Access, "refresh_token": t.Refresh})
	out, err := a.kms.Encrypt(ctx, &kms.EncryptInput{KeyId: &a.keyID, Plaintext: pt,
		EncryptionContext: map[string]string{"purpose": kiroSSOPurpose, "person": person}})
	if err != nil {
		return err
	}
	n := func(v int64) types.AttributeValue {
		return &types.AttributeValueMemberN{Value: strconv.FormatInt(v, 10)}
	}
	// A new version: a refresh of the old one still running finds the version moved and drops its result.
	_, err = a.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &a.table, Key: pkValue("PERSON#" + person),
		UpdateExpression: aws.String("SET kirosso_ct = :ct, kirosso_access_exp = :ae, kirosso_refresh_exp = :re, " +
			"kirosso_ver = if_not_exists(kirosso_ver, :zero) + :one, kirosso_status = :ok REMOVE kirosso_lease_until"),
		ExpressionAttributeValues: map[string]types.AttributeValue{
			":ct": &types.AttributeValueMemberB{Value: out.CiphertextBlob}, ":ae": n(t.AccessExp.Unix()),
			":re": n(time.Now().Add(chatgptRefreshFor).Unix()), ":zero": n(0), ":one": n(1),
			":ok": &types.AttributeValueMemberS{Value: "ok"},
		}})
	return err
}

// deleteKiroSSO forgets the sign-in. The version stays, so a refresh still running can't write it back.
func (a *awsPersonAgents) deleteKiroSSO(ctx context.Context, person string) error {
	_, err := a.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &a.table, Key: pkValue("PERSON#" + person),
		UpdateExpression: aws.String("SET kirosso_ver = if_not_exists(kirosso_ver, :zero) + :one " +
			"REMOVE kirosso_ct, kirosso_access_exp, kirosso_refresh_exp, kirosso_status, kirosso_lease_until"),
		ExpressionAttributeValues: map[string]types.AttributeValue{
			":zero": &types.AttributeValueMemberN{Value: "0"}, ":one": &types.AttributeValueMemberN{Value: "1"}}})
	return err
}
