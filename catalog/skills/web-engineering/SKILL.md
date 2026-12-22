---
name: web-engineering
description: "Use when building or reviewing browser UI in any framework: markup, CSS layout, forms, responsive behavior, loading and error states, keyboard access, or web performance."
---

# Web engineering

Framework rules live in the framework skill. For a specific platform API or browser support
question, use `modern-web-guidance` if installed.

## Before writing

Find the design tokens, the component closest to the request, and the page it goes on. Reuse them.
Check the project's browser support policy before using a recent CSS or JavaScript feature.

## Markup

- Use the element that already has the behavior: `button` for actions, `a href` for navigation,
  `dialog`, `details`, `label`, `fieldset`, `table` for data.
- One `h1`, headings in order, landmarks (`main`, `nav`, `header`). No `div` with a click handler.
- Every input has a visible label, the right `type`, `autocomplete` and `inputmode`. A placeholder
  is not a label.
- Use ARIA only when no element fits. Wrong ARIA is worse than none.

## Layout

- Start at 320 px and add space. Use grid and flex with `minmax`, `clamp` and `gap`, not fixed
  widths. Prefer container queries for components.
- Use logical properties and `rem`. The page must work at 200% zoom without horizontal scrolling.
- Test with a very long name, an empty value, 0, 1 and 1,000 items, and a language that runs longer
  than English.
- Interactive targets are at least 24 by 24 CSS pixels, and 44 for touch.

## Behavior

- Cover loading, empty, error, partial and success. An error says what happened and offers a retry.
- Keep filters, tabs and paging in the URL, so reload, back and sharing work.
- Move focus into a dialog when it opens and back to the trigger when it closes. After in-page
  navigation, focus the new heading.
- Announce async results with a live region. Respect `prefers-reduced-motion`.
- Cancel or ignore stale requests while the user types.
- Never insert untrusted HTML without a sanitizer. Tokens do not belong in `localStorage`.

## Performance

Targets at the 75th percentile: LCP 2.5 s, INP 200 ms, CLS 0.1.

- Give images `width` and `height`, a modern format and `srcset`. Never lazy-load the LCP image;
  give it `fetchpriority="high"`.
- Split code by route. Check what a new dependency adds to the bundle before adding it.
- Break tasks longer than 50 ms. Animate `transform` and `opacity` only.
- Measure before and after on a throttled profile; do not claim an improvement without numbers.

## Verify

Run the project's type check, lint, tests and build. Then open the page at 320, 768 and 1280 px,
complete the task with the keyboard only, read the console, and simulate a failed and a slow
request. Report what was checked in a real browser and what was not.
