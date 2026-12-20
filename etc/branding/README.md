# Kamio and Neon

Both products use a rounded orange square. Kamio keeps the square plain.
Neon adds its diagonal strokes in dark ink so the two apps are easy to tell
apart. Use [the same SVG](icon.svg) in the workspace, on the welcome screen
and in the Mac app bundle.

Kamio's `sub/kamio-frontend/src/style.css` defines the shared dark palette.
[Neon's theme](../../crates/app/src/theme.json) adds a light version. Keep
[Typst previews](../../crates/typst/src/page.css) in step with the editor.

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

![Markdown in Neon Dark](screenshot.png)

![Typst in Neon Light](typst.png)
