package main

// An org's AWS accounts (Quark Cloud's Connections page): the org creates a role in its account that trusts this
// Quark Cluster's own AWS identity, with an external id Quark Cloud keeps for the org. Quark Cloud decides who may
// use an account; this gateway, which holds the AWS identity the role trusts, only assumes it when asked:
//
//	POST /_aws/assume  Bearer CLUSTER_API_TOKEN
//	     {"role_arn": "arn:aws:iam::123456789012:role/QuarkAgents", "external_id": "...", "session": "quark-ada",
//	      "seconds": 3600}
//	  200 {"AccessKeyId", "SecretAccessKey", "Token", "Expiration"}: the container-credentials shape, which Quark
//	      Cloud hands a runtime's core for its workers. Nothing is kept here.
//	  422 {"error": {"code": "refused"}}: AWS refused (the trust policy no longer names Quark, or the external id
//	      differs); 400 for a malformed request; 502 when AWS can't be reached.

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"regexp"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/sts"
	"github.com/aws/smithy-go"
)

const awsAssumePath = "/_aws/assume"

var (
	roleARN     = regexp.MustCompile(`^arn:aws(-[a-z]+)*:iam::\d{12}:role/[\w+=,.@/-]{1,512}$`)
	externalID  = regexp.MustCompile(`^[\w+=,.@:/-]{2,1000}$`)
	sessionName = regexp.MustCompile(`^[\w+=,.@-]{2,64}$`)
)

// awsCredentials is the container-credentials endpoint's answer.
type awsCredentials struct {
	AccessKeyID     string `json:"AccessKeyId"`
	SecretAccessKey string `json:"SecretAccessKey"`
	Token           string `json:"Token"`
	Expiration      string `json:"Expiration"`
}

// errRoleRefused is AWS refusing to let this Quark Cluster assume the role.
var errRoleRefused = errors.New("AWS refused the role")

// roleAssumer assumes an org's role with this Quark Cluster's own AWS identity.
type roleAssumer interface {
	Assume(ctx context.Context, role, externalID, session string, seconds int32) (awsCredentials, error)
}

type stsRoles struct{ sts *sts.Client }

func (s stsRoles) Assume(ctx context.Context, role, extID, session string, seconds int32) (awsCredentials, error) {
	out, err := s.sts.AssumeRole(ctx, &sts.AssumeRoleInput{
		RoleArn: aws.String(role), ExternalId: aws.String(extID), RoleSessionName: aws.String(session),
		DurationSeconds: aws.Int32(seconds),
	})
	if err != nil {
		var api smithy.APIError
		if errors.As(err, &api) && (api.ErrorCode() == "AccessDenied" || api.ErrorCode() == "AccessDeniedException") {
			// AWS's message names what was denied (the trust policy, sts:TagSession, an SCP); keep it for the log.
			return awsCredentials{}, fmt.Errorf("%w: %s", errRoleRefused, api.ErrorMessage())
		}
		return awsCredentials{}, err
	}
	c := out.Credentials
	return awsCredentials{AccessKeyID: aws.ToString(c.AccessKeyId), SecretAccessKey: aws.ToString(c.SecretAccessKey),
		Token: aws.ToString(c.SessionToken), Expiration: aws.ToTime(c.Expiration).UTC().Format(time.RFC3339)}, nil
}

func (c *clusters) assumeRole(w http.ResponseWriter, r *http.Request) {
	if !c.authorized(r) {
		clusterError(w, http.StatusUnauthorized, "unauthorized", "Quark Cloud's token is required")
		return
	}
	if r.Method != http.MethodPost {
		clusterError(w, http.StatusMethodNotAllowed, "method_not_allowed", "POST")
		return
	}
	if c.roles == nil {
		clusterError(w, http.StatusNotFound, "not_configured", "this Quark Cluster assumes no AWS roles")
		return
	}
	var req struct {
		RoleARN    string `json:"role_arn"`
		ExternalID string `json:"external_id"`
		Session    string `json:"session"`
		Seconds    int32  `json:"seconds"`
	}
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 16<<10)).Decode(&req); err != nil ||
		!roleARN.MatchString(req.RoleARN) || !externalID.MatchString(req.ExternalID) ||
		!sessionName.MatchString(req.Session) {
		clusterError(w, http.StatusBadRequest, "bad_request", "role_arn, external_id and session are required")
		return
	}
	// AWS's own bounds for a role's session; the role's maximum may be lower, which AWS refuses.
	if req.Seconds == 0 {
		req.Seconds = 3600
	}
	if req.Seconds < 900 || req.Seconds > 43200 {
		clusterError(w, http.StatusBadRequest, "bad_request", "seconds is 900 to 43200")
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 15*time.Second)
	defer cancel()
	creds, err := c.roles.Assume(ctx, req.RoleARN, req.ExternalID, req.Session, req.Seconds)
	switch {
	case errors.Is(err, errRoleRefused):
		slog.Info("aws role refused", "role", req.RoleARN, "err", err)
		clusterError(w, http.StatusUnprocessableEntity, "refused", "AWS refused the role")
		return
	case err != nil:
		slog.Warn("aws assume role", "role", req.RoleARN, "err", err)
		clusterError(w, http.StatusBadGateway, "unavailable", "AWS couldn't be reached")
		return
	}
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	_ = json.NewEncoder(w).Encode(creds)
}
