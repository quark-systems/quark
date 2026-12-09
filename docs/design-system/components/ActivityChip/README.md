# ActivityChip

A small mono chip naming what an activity moment is about: a pull request, worker, issue or file. Give it `href` and it becomes a link that opens that object.

- Keep the label short: `#396`, the worker's title, the issue's title or a file path. Never show a bare issue id.
- Use it only inside an `ActivityLog` moment's `chips`. For a full card about an object in a message, use `ObjectRef`.
- In the app this is `ActivityChip` in `ui/ActivityLog.tsx`.
