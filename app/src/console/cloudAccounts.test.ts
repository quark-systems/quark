import { describe, expect, it } from "vitest";
import { ApiError, type CloudAccount } from "./api";
import { accountDigits, accountOk, accountRefusal, accountTail, arnOk, arnUnderPath, cloudAccountLine, myCloudAccountLine, ownRoleCommand, passRolesProblem, passRolesTyped, roleName } from "./CloudAccounts";

const account: CloudAccount = { id: "ca_1", provider: "aws", name: "Acme dev", account: "441809324821", role_arn: "arn:aws:iam::441809324821:role/team/QuarkAgents", everyone: true, state: "working" };
const names = (ids: string[]) => ids.map((id) => ({ u1: "Dana Okafor", u2: "Sam Lee" })[id] ?? id);

describe("cloud accounts", () => {
  it("reads the roles agents may pass, one ARN a line, and says what is wrong with them", () => {
    const cfn = "arn:aws:iam::022707028066:role/sandbox-cfn";
    const inst = "arn:aws:iam::022707028066:role/team/training-instance";
    expect(passRolesTyped(` ${cfn}\n\n${inst}, ${cfn} `)).toEqual([cfn, inst]);
    expect(passRolesTyped("  ")).toEqual([]);
    const problem = (roles: string[]) => passRolesProblem(roles, "022707028066", "/quark-agents/");
    expect(problem([cfn, inst])).toBeNull();
    expect(problem(["arn:aws:iam::441809324821:role/x"])).toContain("isn't a role in account 022707028066");
    expect(problem(["sandbox-cfn"])).toContain("isn't a role");
    expect(problem(["arn:aws:iam::022707028066:role/quark-agents/Agents"])).toBe("Agents is under /quark-agents/, which agents may pass already.");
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
    expect(accountDigits("4418 0932-4821")).toBe("441809324821");
    expect(accountOk("4418 0932 4821")).toBe(true);
    expect(accountOk("44180932482")).toBe(false);
    expect(accountOk("44180932482a")).toBe(false);
    expect(accountTail("441809324821")).toBe("…4821");
  });
  it("knows a role ARN from other text", () => {
    expect(arnOk(" arn:aws:iam::441809324821:role/QuarkAgents ")).toBe(true);
    expect(arnOk("arn:aws-us-gov:iam::441809324821:role/team/QuarkAgents")).toBe(true);
    expect(arnOk("arn:aws:iam::441809324821:user/dana")).toBe(false);
    expect(arnOk("QuarkAgents")).toBe(false);
    expect(roleName(account.role_arn)).toBe("QuarkAgents");
    expect(roleName("QuarkAgents")).toBe("QuarkAgents");
  });
  it("says who may use an account", () => {
    expect(cloudAccountLine(account, names)).toBe("Account …4821 · role QuarkAgents · everyone may use it");
    expect(cloudAccountLine({ ...account, everyone: false, people: ["u1", "u2"] }, names)).toBe("Account …4821 · role QuarkAgents · Dana Okafor and Sam Lee only");
    expect(cloudAccountLine({ ...account, everyone: false, people: [] }, names)).toMatch(/nobody may use it yet$/);
    expect(cloudAccountLine({ ...account, everyone: false, may_use: true }, names)).toMatch(/you may use it$/);
    expect(cloudAccountLine({ ...account, everyone: false, may_use: false }, names)).toMatch(/only some people may use it$/);
  });
  it("puts a refusal in words", () => {
    expect(accountRefusal(new ApiError("x", 422, "refused", {}), "441809324821")).toMatch(/^AWS refused the role/);
    expect(accountRefusal(new ApiError("x", 409, "exists", {}), "441809324821")).toBe("This role is already added for the org.");
    expect(accountRefusal(new ApiError("x", 400, null, {}), "4418 0932 4821")).toMatch(/isn't in account 441809324821/);
    expect(accountRefusal(new ApiError("That role is in Quark's own account.", 400, "own_account", {}), "441809324821")).toBe("That role is in Quark's own account.");
    expect(accountRefusal(new Error("offline"), "1")).toBe("offline");
  });
  it("tells a person what an org lets them use", () => {
    expect(myCloudAccountLine({ org: "o1", org_name: "Acme Robotics", id: "ca_1", name: "Acme dev", account: "441809324821", provider: "aws", state: "working" }))
      .toBe("Acme dev (…4821) · through Acme Robotics, nothing to connect");
  });
});

describe("roles in Quark Cloud's own account", () => {
  it("must be in that account and under its agent path", () => {
    expect(arnUnderPath("arn:aws:iam::022707028066:role/quark-agents/data", "022707028066", "/quark-agents/")).toBe(true);
    expect(arnUnderPath("arn:aws:iam::022707028066:role/Admin", "022707028066", "/quark-agents/")).toBe(false);
    expect(arnUnderPath("arn:aws:iam::022707028066:role/x/quark-agents/data", "022707028066", "/quark-agents/")).toBe(false);
    expect(arnUnderPath("arn:aws:iam::441809324821:role/quark-agents/data", "022707028066", "/quark-agents/")).toBe(false);
  });
});
