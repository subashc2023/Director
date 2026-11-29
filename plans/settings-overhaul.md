# Settings overhaul: grouped pages, a header per page, a phone list

Status: done 2026-11-29: steps 1 and 2 built on branch `settings-overhaul`. The user said "go ahead
with settings overhaul" (2026-11-29) after the grouping below was proposed.

## Goal

The user, 2026-11-29: make the settings page nicer, and think about the ordering and grouping of
the items in its left sidebar and whether everything is in the right place.

Today the sidebar lists ten pages in no order: Account, Notifications, Director, Organizations,
Providers, Models, Usage, Machines, Appearance and All accounts. Account is one long page with
the profile, the password, passkeys, sign-ins, the data export and deleting the account. On a
phone the ten names sit in one row that scrolls sideways.

## Decisions

### 1. Four groups, by whose setting it is

| Group | Pages | Applies to |
| --- | --- | --- |
| You | Profile, Security, Notifications, Appearance | your account, this browser |
| Agents | Director, Models, Machines | the chats and agents you run |
| Teams | Organizations, Providers, Usage | teams and what they spend |
| Server | All accounts | everyone, for the server's owner only |

A group's name is a small heading in the sidebar, styled like the right sidebar's panel headings.
The Server group shows only to the server's owner, as All accounts does today.

### 2. Account becomes Profile and Security

- **Profile:** name and email, Your data (the export) and Delete account.
- **Security:** password, passkeys (with Sign in by email) and sign-ins.

The places that send you to passkeys (the phone nudge, the passkey notes) open Security. The
user menu's Settings opens the first page, Profile.

### 3. A header per page

The dialog's header names the open page, with one short line under it saying what it applies
to: "This browser" for Appearance, "A team you manage" for Providers, and so on. "Settings"
moves to the top of the sidebar, over the groups. The header sits over the page only, so the
sidebar and the page each have a top line of their own.

### 4. On a phone, a list you tap into

Under 720px the dialog shows the groups as a full-width list, one row per page with a chevron.
Tapping a row opens that page with a Back button in its header. The user menu's Settings opens
the list there; a link to a page (such as Add a key) opens that page. It is CSS over one
extra value, "index", for the dialog: the list on a phone, Profile on a wider screen.

### 5. A setting's name on the left, its control on the right

The Director page's settings become rows: the name, and a short hint under it where one is
needed, on the left; the field or menu on the right. Rows stack on a phone. The forms that
take a password (Profile, Security) stay as they are: they are forms, not settings.

The Director page's Notes and Tools sections, which only said where those live, become one
row each with a link: Notes opens the Prompt tab; Tools says where to set them.

## What stays where it is, and why

Three moves were proposed with the grouping and dropped once the code was read:

- **Deleting old wiki pages for good** stays under Usage → Storage. It is there to free room,
  and the account menu's warning at 80% of the storage limit opens Usage.
- **Sharing a machine's models with a team** stays in both places. Machines is where a machine's
  owner shares it; a team under Organizations shows what is shared with it, and its managers can
  stop a share they don't own.
- **Providers** already names each team as "Org · Team", and everyone manages at least their
  personal team, so there is nobody to hide it from.

## Steps

1. The groups, the page header, Profile and Security, and the phone list.
2. The Director page's rows and its two notes.

Each step is a commit after this plan's own, and the three go in one pull request.

Each step is checked on a local daemon with its own data folder, in both themes and at phone
width, before its PR.

## Progress

- **2026-11-29, step 1.** The groups, the page header, Profile and Security, and the phone list,
  with the server's messages and the docs saying Security or Profile where they said Account.
  Checked on the local daemon: both widths, focus moving to Back and back to the row.
- **2026-11-29, step 2.** The Director page in rows, and Notes and Tools as links (Tools opens a
  new chat with the right sidebar's Tools tab). Number fields now take the text fields' style,
  which also fixes the Config tab's budget field. Checked dark and light, desktop and phone.
