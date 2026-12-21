package main

// A person's ChatGPT sign-in for Codex at the edge. Quark Cloud runs OpenAI's device sign-in for Codex on its You page
// and hands the tokens it got here, as the "chatgpt" person agent, then forgets them. This gateway seals them into
// PERSON#<user> beside the person's keys; github-credential-provider puts the access token in Authorization on
// chatgpt.com for every runtime the person owns (egress-rules-person-agent-chatgpt.yaml), and refreshes it with
// OpenAI's rotating refresh tokens, one refresh at a time across replicas (the same lease as GitHub user tokens).
//
//	chatgpt_ct          B  KMS ciphertext of {"access_token","refresh_token"}, context {purpose: chatgpt-token, person}
//	chatgpt_access_exp  N  unix seconds        chatgpt_refresh_exp N  unix seconds (OpenAI gives none: far ahead)
//	chatgpt_ver         N  bumped on every token write      chatgpt_lease_until N  refresh lease (unix seconds)
//	chatgpt_status      S  "ok" | "reauth_required"

import (
	"context"
	"encoding/base64"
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
	chatgptAttr    = "chatgpt"
	chatgptPurpose = "chatgpt-token"
	// chatgptTokensMax bounds the tokens Quark Cloud hands over: two JWTs and a number.
	chatgptTokensMax = 16 << 10
	// chatgptRefreshFor stands in for the refresh token's lifetime, which OpenAI doesn't give: the provider refreshes
	// until OpenAI refuses, then the person signs in again.
	chatgptRefreshFor = 10 * 365 * 24 * time.Hour
)

// chatgptTokens is a ChatGPT sign-in as Quark Cloud hands it over.
type chatgptTokens struct {
	Access, Refresh string
	AccessExp       time.Time
}

// parseChatGPTTokens reads Quark Cloud's {"access_token", "refresh_token", "expires_in"} (seconds; when absent, the
// access token's own exp). Only a pair that can be refreshed: the provider would hand out a dead token otherwise.
func parseChatGPTTokens(raw string, now time.Time) (chatgptTokens, bool) {
	if raw == "" || len(raw) > chatgptTokensMax {
		return chatgptTokens{}, false
	}
	var b struct {
		Access    string `json:"access_token"`
		Refresh   string `json:"refresh_token"`
		ExpiresIn int64  `json:"expires_in"`
	}
	if json.Unmarshal([]byte(raw), &b) != nil {
		return chatgptTokens{}, false
	}
	token := func(s string) bool { return s != "" && len(s) <= 8192 && !strings.ContainsAny(s, " \t\r\n\"") }
	if !token(b.Access) || !token(b.Refresh) {
		return chatgptTokens{}, false
	}
	exp := now.Add(time.Duration(b.ExpiresIn) * time.Second)
	if b.ExpiresIn <= 0 {
		e, ok := jwtExpiry(b.Access)
		if !ok {
			return chatgptTokens{}, false
		}
		exp = e
	}
	if !exp.After(now) {
		return chatgptTokens{}, false
	}
	return chatgptTokens{Access: b.Access, Refresh: b.Refresh, AccessExp: exp}, true
}

// jwtExpiry is a JWT's exp, read without checking its signature (OpenAI checks it; this only schedules refreshes).
func jwtExpiry(tok string) (time.Time, bool) {
	parts := strings.Split(tok, ".")
	if len(parts) != 3 {
		return time.Time{}, false
	}
	raw, err := base64.RawURLEncoding.DecodeString(parts[1])
	if err != nil {
		return time.Time{}, false
	}
	var c struct {
		Exp int64 `json:"exp"`
	}
	if json.Unmarshal(raw, &c) != nil || c.Exp <= 0 {
		return time.Time{}, false
	}
	return time.Unix(c.Exp, 0), true
}

func chatgptContext(person string) map[string]string {
	return map[string]string{"purpose": chatgptPurpose, "person": person}
}

func (a *awsPersonAgents) SaveChatGPT(ctx context.Context, person string, t chatgptTokens) error {
	pt, _ := json.Marshal(map[string]string{"access_token": t.Access, "refresh_token": t.Refresh})
	out, err := a.kms.Encrypt(ctx, &kms.EncryptInput{KeyId: &a.keyID, Plaintext: pt, EncryptionContext: chatgptContext(person)})
	if err != nil {
		return err
	}
	n := func(v int64) types.AttributeValue {
		return &types.AttributeValueMemberN{Value: strconv.FormatInt(v, 10)}
	}
	// A new version: a refresh of the old one still running finds the version moved and drops its result.
	_, err = a.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &a.table, Key: pkValue("PERSON#" + person),
		UpdateExpression: aws.String("SET chatgpt_ct = :ct, chatgpt_access_exp = :ae, chatgpt_refresh_exp = :re, " +
			"chatgpt_ver = if_not_exists(chatgpt_ver, :zero) + :one, chatgpt_status = :ok REMOVE chatgpt_lease_until"),
		ExpressionAttributeValues: map[string]types.AttributeValue{
			":ct": &types.AttributeValueMemberB{Value: out.CiphertextBlob}, ":ae": n(t.AccessExp.Unix()),
			":re": n(time.Now().Add(chatgptRefreshFor).Unix()), ":zero": n(0), ":one": n(1),
			":ok": &types.AttributeValueMemberS{Value: "ok"},
		}})
	return err
}

// deleteChatGPT forgets the sign-in. The version stays, so a refresh still running can't write it back.
func (a *awsPersonAgents) deleteChatGPT(ctx context.Context, person string) error {
	_, err := a.ddb.UpdateItem(ctx, &dynamodb.UpdateItemInput{TableName: &a.table, Key: pkValue("PERSON#" + person),
		UpdateExpression: aws.String("SET chatgpt_ver = if_not_exists(chatgpt_ver, :zero) + :one " +
			"REMOVE chatgpt_ct, chatgpt_access_exp, chatgpt_refresh_exp, chatgpt_status, chatgpt_lease_until"),
		ExpressionAttributeValues: map[string]types.AttributeValue{
			":zero": &types.AttributeValueMemberN{Value: "0"}, ":one": &types.AttributeValueMemberN{Value: "1"}}})
	return err
}
