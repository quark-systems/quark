// Choosing what someone may do in an org, as radio cards: the role's name and one line on what it
// allows. The Owner card shows only to owners. The words here are the only description of roles
// in the product, so menus and tables read them from ROLES too.
import React from "react";
import { RadioGroup } from "radix-ui";

export type OrgRole = "member" | "admin" | "owner";

export const ROLES: { value: OrgRole; label: string; can: string; short: string }[] = [
  { value: "member", label: "Member", can: "Creates and runs their own projects with the agents the org allows.", short: "Their own projects" },
  { value: "admin", label: "Admin", can: "Also manages people, agents, usage and org settings.", short: "Also people, agents, usage, settings" },
  { value: "owner", label: "Owner", can: "Also changes owners and can delete the org.", short: "Also owners and deleting the org" },
];

/** A role's name as shown everywhere: "Admin". Roles this build does not offer read as Member. */
export function roleLabel(role: string): string {
  return ROLES.find((r) => r.value === role)?.label ?? "Member";
}

export function RolePicker({ value, onChange, canGrantOwner = false, name = "role", disabled, testid }: {
  value: OrgRole;
  onChange: (role: OrgRole) => void;
  /** The person choosing is an owner, so Owner is offered. */
  canGrantOwner?: boolean;
  name?: string;
  disabled?: boolean;
  testid?: string;
}) {
  return (
    <RadioGroup.Root name={name} value={value} disabled={disabled} onValueChange={(v) => onChange(v as OrgRole)} aria-label="Role" data-testid={testid}
      className="flex min-w-0 flex-col gap-2">
      {ROLES.filter((r) => r.value !== "owner" || canGrantOwner || value === "owner").map((r) => (
        <RadioGroup.Item key={r.value} value={r.value} data-testid={testid ? `${testid}-${r.value}` : undefined}
          className="group flex cursor-pointer items-start gap-2.5 rounded-m border border-line-2 bg-transparent px-3 py-2.5 text-left transition-colors hover:border-fg/20 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent disabled:cursor-default disabled:opacity-55 data-[state=checked]:border-accent data-[state=checked]:bg-accent/8">
          <span className="mt-0.5 grid size-4 flex-none place-items-center rounded-full border border-line-2 bg-surface-1 group-data-[state=checked]:border-accent">
            <RadioGroup.Indicator className="size-2 rounded-full bg-accent" />
          </span>
          <span className="flex min-w-0 flex-col">
            <span className="font-sans text-control font-semibold text-fg">{r.label}</span>
            <span className="font-sans text-s text-dim">{r.can}</span>
          </span>
        </RadioGroup.Item>
      ))}
    </RadioGroup.Root>
  );
}
