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
//
// A role in this Quark Cluster's own AWS account (AWS_AGENT_GUARD_POLICY_ARN set, terraform allow_own_account_roles)
// is assumed only under /quark-agents/, only when AWS refuses it with a wrong external id (so no other org can use
// it), and always with the guard policy as a session policy, which keeps the session off Quark's own resources
// whatever the role allows (infra/terraform/envs/eks-quark/agent_guard.tf). The gateway's IAM also refuses any role
// here that isn't tagged QuarkAgentRole = true.
//
// The guard lets agents pass (iam:PassRole) roles under /quark-agents/ and, only to CloudFormation and EC2, the roles
// an org admin listed on the account ("pass_roles": full role ARNs in the same account, at most 10). The gateway hands
// those to AWS as session tags QuarkPassRole0..9, which the guard reads; agents can't change a session's tags.

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"regexp"
	"strings"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/sts"
	ststypes "github.com/aws/aws-sdk-go-v2/service/sts/types"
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

// roleAssumer assumes an org's role with this Quark Cluster's own AWS identity. guard, when set, is a managed policy
// ARN added as a session policy: the session gets only what both the role and the guard allow.
// pass is the roles the session may pass, as their path and name after "role/" (session tags the guard reads).
type roleAssumer interface {
	Assume(ctx context.Context, role, externalID, session string, seconds int32, guard string, pass []string) (awsCredentials, error)
}

// maxPassRoles and passRoleTag: the guard reads QuarkPassRole0..9 (agent_guard.tf pass_role_slots).
const (
	maxPassRoles = 10
	passRoleTag  = "QuarkPassRole"
)

// passRoleNames checks the roles an admin let agents pass with an agent role in Quark's own account and returns each
// one's path and name, for the session's tags. Failing closed: each is a role in that same account, outside
// /quark-agents/ (agents may pass those already), with a name AWS takes as a tag value. The guard still refuses
// Quark's own roles whatever is listed.
func passRoleNames(own ownAccount, pass []string) ([]string, error) {
	if len(pass) > maxPassRoles {
		return nil, fmt.Errorf("at most %d roles to pass", maxPassRoles)
	}
	names := make([]string, 0, len(pass))
	for _, r := range pass {
		if !roleARN.MatchString(r) || roleAccount(r) != own.id || roleIsAgentRole(r) {
			return nil, fmt.Errorf("not a role agents may pass here: %q", r)
		}
		_, name, _ := strings.Cut(r, ":role/")
		if len(name) > 256 {
			return nil, fmt.Errorf("role name too long for a session tag: %q", r)
		}
		names = append(names, name)
	}
	return names, nil
}

// agentRolePath is where roles in Quark's own account must live (agent_guard.tf).
const agentRolePath = "/quark-agents/"

// ownAccount is this Quark Cluster's own AWS account and the guard its agents' sessions carry there; zero when
// roles in it are not allowed.
type ownAccount struct {
	id    string // 12 digits, from the guard's ARN
	guard string // AWS_AGENT_GUARD_POLICY_ARN
}

func ownAccountFromGuard(guard string) (ownAccount, error) {
	if guard == "" {
		return ownAccount{}, nil
	}
	m := guardARN.FindStringSubmatch(guard)
	if m == nil {
		return ownAccount{}, fmt.Errorf("AWS_AGENT_GUARD_POLICY_ARN is not a policy ARN: %q", guard)
	}
	return ownAccount{id: m[1], guard: guard}, nil
}

var guardARN = regexp.MustCompile(`^arn:aws(?:-[a-z]+)*:iam::(\d{12}):policy/[\w+=,.@/-]{1,512}$`)

// roleAccount is the 12-digit account of a role ARN that roleARN matched.
func roleAccount(role string) string {
	_, rest, _ := strings.Cut(role, ":iam::")
	acct, _, _ := strings.Cut(rest, ":")
	return acct
}

// roleIsAgentRole: a role in Quark's own account is an agent role only under /quark-agents/.
func roleIsAgentRole(role string) bool {
	_, name, _ := strings.Cut(role, ":role")
	return strings.HasPrefix(name, agentRolePath)
}

// ownAccountRule decides how a role may be assumed, failing closed:
//   - another account's role: plainly, the org's own trust policy and external id are the guard;
//   - a role in Quark's own account, when that is off: never (an agent next to Quark's own resources);
//   - one there outside /quark-agents/: never (Quark's own roles, the account's admin roles);
//   - an agent role there: only with the guard as a session policy.
func ownAccountRule(own ownAccount, role string) (guard string, ok bool, why string) {
	inOwnAccount := own.id != "" && roleAccount(role) == own.id
	switch {
	case !inOwnAccount:
		// Another account (or roles here are off, which the gateway's IAM enforces: gateway_iam.tf).
		return "", true, ""
	case !roleIsAgentRole(role):
		return "", false, "a role in Quark's own AWS account must be under " + agentRolePath
	default:
		return own.guard, true, ""
	}
}

type stsRoles struct{ sts *sts.Client }

func (s stsRoles) Assume(ctx context.Context, role, extID, session string, seconds int32, guard string, pass []string) (awsCredentials, error) {
	in := &sts.AssumeRoleInput{
		RoleArn: aws.String(role), ExternalId: aws.String(extID), RoleSessionName: aws.String(session),
		DurationSeconds: aws.Int32(seconds),
	}
	if guard != "" {
		in.PolicyArns = []ststypes.PolicyDescriptorType{{Arn: aws.String(guard)}}
	}
	for i, name := range pass {
		in.Tags = append(in.Tags, ststypes.Tag{Key: aws.String(fmt.Sprintf("%s%d", passRoleTag, i)), Value: aws.String(name)})
	}
	out, err := s.sts.AssumeRole(ctx, in)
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
		// Roles agents may pass with an agent role in Quark's own account; ignored elsewhere, where the role decides.
		PassRoles []string `json:"pass_roles"`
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
	guard, ok, why := ownAccountRule(c.own, req.RoleARN)
	if !ok {
		slog.Info("aws role refused", "role", req.RoleARN, "why", why)
		clusterError(w, http.StatusUnprocessableEntity, "refused", why)
		return
	}
	var pass []string
	if guard != "" && len(req.PassRoles) > 0 {
		var err error
		if pass, err = passRoleNames(c.own, req.PassRoles); err != nil {
			clusterError(w, http.StatusBadRequest, "bad_request", "pass_roles: "+err.Error())
			return
		}
	}
	ctx, cancel := context.WithTimeout(r.Context(), 15*time.Second)
	defer cancel()
	if guard != "" {
		// In Quark's own account the trust policy must name the org's external id: a role that also lets a wrong one
		// in could be used by any org that knows its ARN.
		_, err := c.roles.Assume(ctx, req.RoleARN, "quark-wrong-external-id", "quark-check", 900, guard, nil)
		if err == nil {
			slog.Info("aws role refused", "role", req.RoleARN, "why", "accepts any external id")
			clusterError(w, http.StatusUnprocessableEntity, "refused", "the role's trust policy must require your org's external id")
			return
		}
		if !errors.Is(err, errRoleRefused) {
			slog.Warn("aws assume role", "role", req.RoleARN, "err", err)
			clusterError(w, http.StatusBadGateway, "unavailable", "AWS couldn't be reached")
			return
		}
	}
	creds, err := c.roles.Assume(ctx, req.RoleARN, req.ExternalID, req.Session, req.Seconds, guard, pass)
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
