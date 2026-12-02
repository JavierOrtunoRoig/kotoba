# Issue labels

Use labels to describe a ticket's triage state, work type, priority, and affected area.
Apply the labels that help someone find or pick up the ticket. Keep the effort
estimate in the issue body.

## Triage

The skills speak in terms of five canonical triage roles. This file maps those roles to the actual label strings used in this repo's issue tracker.

| Label in mattpocock/skills | Label in our tracker | Meaning                                  |
| -------------------------- | -------------------- | ---------------------------------------- |
| `needs-triage`             | `needs-triage`       | Maintainer needs to evaluate this issue  |
| `needs-info`               | `needs-info`         | Waiting on reporter for more information |
| `ready-for-agent`          | `ready-for-agent`    | Fully specified, ready for an AFK agent  |
| `ready-for-human`          | `ready-for-human`    | Requires human implementation            |
| `wontfix`                  | `wontfix`            | Will not be actioned                     |

When a skill mentions a role (e.g. "apply the AFK-ready triage label"), use the corresponding label string from this table.

## Priority

| Label | Use when |
| --- | --- |
| `priority:p1` | There is a risk of data loss or a serious blocker, such as a failed restore replacing the active library. |
| `priority:p2` | A primary workflow is significantly affected, such as the widget losing an answer in progress. |
| `priority:p3` | The issue causes localized friction or requires an uncommon trigger. |

Use at most one priority label. Leave it unset when priority has yet to be decided.

## Area

| Label | Use when |
| --- | --- |
| `area:anki` | The issue concerns Anki deck import, linking, or AnkiConnect synchronization. |
| `area:practice` | The issue concerns word eligibility, reviews, or the widget. |
| `area:data` | The issue concerns backups, restoration, or library integrity. |

Apply multiple area labels when the issue affects more than one of these workflows.

## Work type

| Label | Use when |
| --- | --- |
| `bug` | Existing behavior is wrong. |
| `enhancement` | The issue requests new or improved behavior. |
| `documentation` | The change updates project or user documentation. |
| `accessibility` | The issue addresses a barrier for people with disabilities. |
| `architecture` | The issue proposes a verifiable improvement to internal module design. |
| `discovery` | Research or a prototype will resolve a product decision. The ticket should name that decision. |

## Other existing labels

| Label | Use when |
| --- | --- |
| `good first issue` | The issue is suitable for a new contributor. |
| `help wanted` | The issue would benefit from outside help. |
| `duplicate` | An existing issue or pull request already tracks the work. |
| `invalid` | The report does not apply to Kotoba. |
| `question` | The issue asks for information. |
| `dependencies` | A pull request updates dependency files. |
| `rust` | A dependency pull request updates Rust code or packages. |
| `javascript` | A dependency pull request updates JavaScript code or packages. |
| `github_actions` | A dependency pull request updates GitHub Actions. |
