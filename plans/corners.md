# Corners: clear of a phone's curved screen, and Square or Round

Status: done 2026-11-29: steps 1 and 2 built on branch `corners`. The user said "go ahead"
(2026-11-29) after the two parts below were proposed.

## Goal

The user, 2026-11-29: the corners get cut off by curved screens; perhaps an option in Settings
between the current sharp look and rounded corners.

In the home-screen app (the manifest's `standalone`) the bottom bar reaches the bottom of the
screen, so Send, Attach and the account square sit in its curved corners, under the home
indicator. The page doesn't ask for the screen's safe areas (`viewport-fit=cover`), so it has no
insets to pad by. Rounding alone wouldn't fix that: a phone's screen corner is about 50pt round,
and a button's corner a few pixels.

## Decisions

### 1. The bars stay clear of the screen's edges, in both looks

- The viewport asks for `viewport-fit=cover`, and base.css names the four insets `--safe-top`,
  `--safe-right`, `--safe-bottom` and `--safe-left` (`env(safe-area-inset-*)`, 0 where there are
  none, as on a desktop).
- The shell pads itself by them. The top and bottom strips take the bars' colour, so a bar looks
  taller and its buttons sit above the home indicator; the side strips (a phone on its side) take
  the page's.
- What sits on the bottom edge moves up by the bottom inset: the account menu, the bottom-right
  corner's menu, and the end of a message's sheet. The settings dialog leaves room for the top and
  bottom insets.

### 2. Appearance → Corners: Square or Round

- **Square** is today's look and the default.
- **Round** uses three radii from base.css: small (4px) for chips, tags and inline code; medium
  (6px) for buttons, fields, cards, messages, tool calls and code blocks; large (10px) for dialogs,
  menus and the sheet's top. The switch's track and the account avatar become round.
- The frame stays square in both: the bars, the sidebars, the corner squares and their tabs are
  the window's edges, not boxes on the page.
- Round's rules are all in one file, `styles/corners.css`, under `:root[data-corners="round"]`.
  No other rule sets `border-radius`, so Square is unchanged by construction. `prefs.ts` stores
  `corners` and puts it on `<html>` as it does the tool and message styles.

## Steps

1. The safe areas.
2. Corners: the preference, the setting and `styles/corners.css`.

Each step is a commit after this plan's own, and the three go in one pull request.

Each is checked on a local daemon at phone and desktop width, in both themes. The pane has no
safe areas, so step 1 is checked there by setting the four variables by hand, and on a real phone
only once deployed.

## Progress

- **2026-11-29, step 1.** The viewport covers the screen, the shell pads by `--safe-*`, and the
  account and corner menus, a message's sheet and the settings dialog leave the same room.
  Checked on the local daemon at phone width with the insets set by hand to an iPhone's (47px
  top, 34px bottom): the bars' buttons, the account menu and Settings sit clear of them. Not yet
  checked on a real phone.
- **2026-11-29, step 2.** Appearance → Corners, after Backgrounds. `corners.css` lists its rules
  in `:where()` so each weighs the same and the exceptions, last, win. A test in
  `themes.test.mjs` fails if another stylesheet sets a radius or a rule in `corners.css` isn't
  under Round. Checked dark and light, desktop and phone: Square computes no radius anywhere, and
  Round keeps the frame and Settings' rows on a phone square. A message's sheet, which needs a
  touch screen, was not opened.
