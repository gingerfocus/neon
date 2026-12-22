# Kamio and Neon

Both products use a rounded orange square. Kamio keeps the square plain.
Neon adds its diagonal strokes in dark ink so the two apps are easy to tell
apart. Use [the same SVG](icon.svg) in the workspace, on the welcome screen
and in the Mac app bundle.

Kamio's `sub/kamio-frontend/src/style.css` defines the shared dark palette.
[Neon's theme](../../crates/app/src/theme.json) adds a light version.

| Role | Dark | Light |
| --- | --- | --- |
| Primary action and active tab line | `#ff5a1f` | `#ff5a1f` |
| Primary hover | `#ff6d38` | `#ff6d38` |
| Text on orange | `#111113` | `#111113` |
| Links, headings in source and selected labels | `#ff8a5c` | `#aa380b` |
| Canvas | `#09090b` | `#ffffff` |
| Sidebar | `#111113` | `#fafafa` |
| Raised surface | `#18181b` | `#f4f4f5` |
| Divider | `#26262b` | `#e4e4e7` |
| Body text | `#f4f4f5` | `#18181b` |
| Secondary text | `#a1a1aa` | `#52525b` |

Use orange sparingly to show what is active or actionable. Reserve red,
yellow, green and blue in the UI for errors, warnings, success and information.
Keep prose neutral in the editor. Markdown and Typst share orange headings
and list markers, green literal text, and bold and italic emphasis. In Typst
code, blue marks functions, cyan marks variables and gold marks numbers
and named arguments. The editor tests require a contrast ratio of at least
4.5 to 1 for syntax colors in both themes.

## Where Neon shows Kamio

Kamio's own artwork marks what is Kamio's:

| File | From `sub/kamio-frontend/src` | Used for |
| --- | --- | --- |
| [kamio-sunset.svg](kamio-sunset.svg) | `sunset.svg`, the sunset mark | Settings and Factory's sign-in page |
| [kamio-factory.svg](kamio-factory.svg) | the cubes in `objects.svg` | Factory |
| [kamio-links.svg](kamio-links.svg) | the sheets in `objects.svg` | Bookmarks |

All three are drawn in orange as line art, whatever their ink. Product headings are set in
a serif (Georgia). Statuses have fixed colors and always an icon as well, never color
alone:

| Status | Color | Dark | Light |
| --- | --- | --- | --- |
| Queued, research | accent | link orange | link orange |
| Working, verify | info | `#60a5fa` | `#1d4ed8` |
| Review, Done, passed, current | ok | `#4ade80` | `#166534` |
| Held, rank, recheck, override | warn | `#facc15` | `#854d0e` |
| Blocked, failed, stale | bad | `#f87171` | `#b91c1c` |

Kamio's web app is dark only; Neon keeps both its themes. The values are in
[brand.rs](../../crates/app/src/brand.rs), and a test requires a contrast ratio of at
least 4.5 to 1.

![Markdown in Neon Dark](screenshot.png)

![Typst in Neon Light](typst.png)
