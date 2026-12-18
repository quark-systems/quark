# ScopeMark

The square mark for what a console page is scoped to.

- `org="Acme Robotics"` draws the org's initials on the action tint.
- No `org` draws the **platform** tile: a server icon on a dark (`ink`) square. It means Quark Cloud Platform, the instance scope, and is never used for an org.
- `size` in px (default 26). Shown in the nav's scope switch, in the org Menu and in `ScopeStrip`.
- In the app: `ui/Scope.tsx` (`ScopeMark`).
