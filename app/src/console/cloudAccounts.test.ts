import { describe, expect, it } from "vitest";
import { ApiError, type CloudAccount } from "./api";
import { accountDigits, accountOk, accountRefusal, accountTail, arnOk, arnUnderPath, cloudAccountLine, myCloudAccountLine, ownRoleCommand, passRolesProblem, passRolesTyped, roleName } from "./CloudAccounts";

const account: CloudAccount = { id: "ca_1", provider: "aws", name: "Acme dev", account: "404040404040", role_arn: "arn:aws:iam::404040404040:role/team/QuarkAgents", everyone: true, state: "working" };
const names = (ids: string[]) => ids.map((id) => ({ u1: "Dana Okafor", u2: "Sam Lee" })[id] ?? id);

describe("cloud accounts", () => {
  it("reads the roles agents may pass, one ARN a line, and says what is wrong with them", () => {
    const cfn = "arn:aws:iam::210987654321:role/sandbox-cfn";
    const inst = "arn:aws:iam::210987654321:role/team/training-instance";
    expect(passRolesTyped(` ${cfn}\n\n${inst}, ${cfn} `)).toEqual([cfn, inst]);
    expect(passRolesTyped("  ")).toEqual([]);
    const problem = (roles: string[]) => passRolesProblem(roles, "210987654321", "/quark-agents/");
    expect(problem([cfn, inst])).toBeNull();
    expect(problem(["arn:aws:iam::404040404040:role/x"])).toContain("isn't a role in account 210987654321");
    expect(problem(["sandbox-cfn"])).toContain("isn't a role");
    expect(problem(["arn:aws:iam::210987654321:role/quark-agents/Agents"])).toBe("Agents is under /quark-agents/, which agents may pass already.");
    expect(problem(Array.from({ length: 11 }, (_, i) => `${cfn}${i}`))).toBe("At most 10 roles.");
    expect(cloudAccountLine({ ...account, pass_roles: [cfn] }, names)).toContain("may pass sandbox-cfn");
    expect(cloudAccountLine({ ...account, pass_roles: [cfn, inst] }, names)).toContain("may pass 2 roles");
  });
  it("gives a CLI command for a role in Quark's own account, since the AWS console can't set a path", () => {
    const cmd = ownRoleCommand({ Statement: [{ Condition: { "it's": "x" } }] }, { role_path: "/quark-agents/", role_tag: { QuarkAgentRole: "true" } });
    expect(cmd).toContain("aws iam create-role --role-name QuarkAgents --path /quark-agents/ \\\n");
    expect(cmd).toContain("--tags 'Key=QuarkAgentRole,Value=true'");
    expect(cmd).toContain(`--assume-role-policy-document '{"Statement":[{"Condition":{"it'\\''s":"x"}}]}'`);
  });
  it("reads an account id however it is typed", () => {
    expect(accountDigits("4040 4040-4040")).toBe("404040404040");
    expect(accountOk("4040 4040 4040")).toBe(true);
    expect(accountOk("40404040404")).toBe(false);
    expect(accountOk("40404040404a")).toBe(false);
    expect(accountTail("404040404040")).toBe("…4040");
  });
  it("knows a role ARN from other text", () => {
    expect(arnOk(" arn:aws:iam::404040404040:role/QuarkAgents ")).toBe(true);
    expect(arnOk("arn:aws-us-gov:iam::404040404040:role/team/QuarkAgents")).toBe(true);
    expect(arnOk("arn:aws:iam::404040404040:user/dana")).toBe(false);
    expect(arnOk("QuarkAgents")).toBe(false);
    expect(roleName(account.role_arn)).toBe("QuarkAgents");
    expect(roleName("QuarkAgents")).toBe("QuarkAgents");
  });
  it("says who may use an account", () => {
    expect(cloudAccountLine(account, names)).toBe("Account …4040 · role QuarkAgents · everyone may use it");
    expect(cloudAccountLine({ ...account, everyone: false, people: ["u1", "u2"] }, names)).toBe("Account …4040 · role QuarkAgents · Dana Okafor and Sam Lee only");
    expect(cloudAccountLine({ ...account, everyone: false, people: [] }, names)).toMatch(/nobody may use it yet$/);
    expect(cloudAccountLine({ ...account, everyone: false, may_use: true }, names)).toMatch(/you may use it$/);
    expect(cloudAccountLine({ ...account, everyone: false, may_use: false }, names)).toMatch(/only some people may use it$/);
  });
  it("puts a refusal in words", () => {
    expect(accountRefusal(new ApiError("x", 422, "refused", {}), "404040404040")).toMatch(/^AWS refused the role/);
    expect(accountRefusal(new ApiError("x", 409, "exists", {}), "404040404040")).toBe("This role is already added for the org.");
    expect(accountRefusal(new ApiError("x", 400, null, {}), "4040 4040 4040")).toMatch(/isn't in account 404040404040/);
    expect(accountRefusal(new ApiError("That role is in Quark's own account.", 400, "own_account", {}), "404040404040")).toBe("That role is in Quark's own account.");
    expect(accountRefusal(new Error("offline"), "1")).toBe("offline");
  });
  it("tells a person what an org lets them use", () => {
    expect(myCloudAccountLine({ org: "o1", org_name: "Acme Robotics", id: "ca_1", name: "Acme dev", account: "404040404040", provider: "aws", state: "working" }))
      .toBe("Acme dev (…4040) · through Acme Robotics, nothing to connect");
  });
});

describe("roles in Quark Cloud's own account", () => {
  it("must be in that account and under its agent path", () => {
    expect(arnUnderPath("arn:aws:iam::210987654321:role/quark-agents/data", "210987654321", "/quark-agents/")).toBe(true);
    expect(arnUnderPath("arn:aws:iam::210987654321:role/Admin", "210987654321", "/quark-agents/")).toBe(false);
    expect(arnUnderPath("arn:aws:iam::210987654321:role/x/quark-agents/data", "210987654321", "/quark-agents/")).toBe(false);
    expect(arnUnderPath("arn:aws:iam::404040404040:role/quark-agents/data", "210987654321", "/quark-agents/")).toBe(false);
  });
});
