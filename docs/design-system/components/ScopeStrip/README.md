# ScopeStrip

The line at the top of every instance admin page saying the person is changing the whole instance, not one org.

- Default text: "**Instance admin.** What you see and change here covers every org on `<host>`." Pass `children` for a page-specific sentence.
- Sits above the page head on Overview, Fleet, Alarms and Sign-in access; never on org pages. With the platform `ScopeMark` in the nav it is the second cue, in words.
- In the app: `ui/Scope.tsx` (`ScopeStrip`).
