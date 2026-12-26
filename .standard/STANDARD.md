# Development Standard

**Status:** draft until version `1.0.0` (see [section 9](#9-changes-to-this-standard))

This document defines the rules a project follows to comply with the standard.
It is independent of any language, CI provider or tool. The
`development-standard` tool is one implementation of it.

The words **MUST**, **MUST NOT**, **SHOULD** and **MAY** are used as described
in [RFC 2119](https://www.rfc-editor.org/rfc/rfc2119). Each rule has a stable
identifier, which is never reused.

## 1. Make targets

The Makefile is the common interface to every project, whatever its language.

- **MAKE-1**: A project MUST have a Makefile in its root directory.
- **MAKE-2**: It MUST provide these targets:

  | Target | Purpose |
  |---|---|
  | `setup` | Prepare a fresh clone for development, including Git hooks |
  | `check` | Run fast static checks, such as formatting and linting |
  | `test` | Run the automated tests |
  | `commit` | Help write a valid commit message |
  | `release` | Prepare a release, or create a prerelease |
  | `publish` | Tag a prepared release |

- **MAKE-3**: It SHOULD provide `build` if the project produces an artifact.
- **MAKE-4**: `check` and `test` MUST exit with a non-zero status on failure,
  MUST NOT require interaction and MUST NOT modify tracked files.
- **MAKE-5**: `check` SHOULD finish within a few seconds, because it runs on
  every commit.

## 2. Commits

- **COMMIT-1**: Commit messages MUST follow
  [Conventional Commits 1.0.0](https://www.conventionalcommits.org/en/v1.0.0/):

  ```text
  <type>[(scope)][!]: <description>

  [body]

  [footers]
  ```

- **COMMIT-2**: The type MUST be one of the following:

  | Type | Use | Release |
  |---|---|---|
  | `feat` | New functionality | minor |
  | `fix` | Bug fix | patch |
  | `perf` | Performance improvement | patch |
  | `refactor` | Code change that does not alter behavior | none |
  | `docs` | Documentation | none |
  | `test` | Tests | none |
  | `build` | Build system or dependencies | none |
  | `ci` | CI configuration | none |
  | `style` | Formatting | none |
  | `chore` | Other maintenance | none |
  | `revert` | Revert of an earlier commit | patch |

- **COMMIT-3**: A breaking change MUST be marked with `!` before the colon, a
  `BREAKING CHANGE:` footer, or both. It can accompany any type.
- **COMMIT-4**: The first line SHOULD be at most 72 characters long and MUST
  NOT end with a period.
- **COMMIT-5**: Merge commits and the default messages written by `git revert`
  are exempt from COMMIT-1. A default revert message counts as `revert`.
- **COMMIT-6**: `fixup!`, `squash!` and `amend!` commits MAY exist locally but
  MUST NOT reach the main branch.

## 3. Repository contents

- **REPO-1**: Commits MUST NOT contain secrets, such as private keys or access
  tokens.
- **REPO-2**: Commits MUST NOT contain unresolved merge conflict markers.
- **REPO-3**: Commits SHOULD NOT add files larger than 5 MiB. A project MAY
  configure a different limit.

## 4. Versions and tags

- **VERSION-1**: Versions MUST follow
  [Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html).
- **VERSION-2**: Release tags MUST be annotated and consist of `v` followed by
  the version, such as `v1.3.0`.
- **VERSION-3**: Tags are the source of truth for released versions. A
  published tag MUST NOT be moved or deleted.
- **VERSION-4**: The next version MUST be calculated from the commits since the
  last stable release, using the highest applicable increment:

  | Change | From `1.0.0` onwards | Before `1.0.0` |
  |---|---|---|
  | Breaking change | major | minor |
  | `feat` | minor | minor |
  | `fix`, `perf`, `revert` | patch | patch |

- **VERSION-5**: A project with no earlier release MUST start at `0.1.0`.
- **VERSION-6**: Moving from `0.x` to `1.0.0` MUST be an explicit decision.
- **VERSION-7**: If files of the project contain its version, the commit of a
  stable release SHOULD update them.

## 5. Changelog

- **CHANGELOG-1**: A project MUST record its stable releases in `CHANGELOG.md`,
  newest first, with the version and the date in `YYYY-MM-DD` format.
- **CHANGELOG-2**: Entries MUST be generated from commits when the release is
  prepared. The author SHOULD review and edit them before publishing.
- **CHANGELOG-3**: Breaking changes MUST be listed prominently. All commits
  that trigger a release MUST be included, and other types MAY be omitted.
- **CHANGELOG-4**: Entries that predate adoption MUST be preserved.

## 6. Releases

- **RELEASE-1**: A release MUST have two steps, which MAY run together:
  1. **Prepare**: calculate the version, update the changelog and commit the
     result as `chore(release): vX.Y.Z`.
  2. **Publish**: tag the commit on the main branch that contains that
     changelog entry.
- **RELEASE-2**: The process MUST work both when the main branch accepts direct
  pushes and when it requires a pull request.
- **RELEASE-3**: A release MUST start from a clean working tree in which
  `make check` and `make test` pass.
- **RELEASE-4**: The tool MUST ask for confirmation before it pushes.
- **RELEASE-8**: The commits that a release includes SHOULD have passed CI
  before it is published. The release commit itself is exempt.

### Prereleases

- **RELEASE-5**: A prerelease MUST use the next stable version followed by an
  identifier and a counter that starts at 1, such as `v1.3.0-rc.1`. The
  identifier MUST be `alpha`, `beta` or `rc`.
- **RELEASE-6**: A prerelease MUST only create a tag, with its notes in the tag
  message. It MUST NOT modify `CHANGELOG.md`.
- **RELEASE-7**: The changelog entry of a stable release MUST cover all changes
  since the previous stable release, including those in prereleases.

## 7. Enforcement

- **ENFORCE-1**: Git hooks SHOULD give early feedback:

  | Hook | Checks |
  |---|---|
  | `pre-commit` | `make check` and REPO rules |
  | `commit-msg` | COMMIT rules |
  | `pre-push` | Tag format |

- **ENFORCE-2**: CI MUST run the same checks and `make test` on every proposed
  change, because local hooks can be skipped and tests can be too slow for them.
- **ENFORCE-3**: CI checks MUST be runnable locally with a single command that
  does not depend on the CI provider.
- **ENFORCE-4**: A project MAY use `warn` mode, which reports violations without
  blocking, while it migrates. Full compliance requires `strict` mode.
- **ENFORCE-5**: The server SHOULD protect the main branch from force pushes and
  deletion, require CI to pass before a pull request is merged, and prevent
  version tags from being moved or deleted. Local hooks cannot guarantee it,
  because `--no-verify` skips them.

## 8. Adoption

- **ADOPT-1**: An existing project MUST record the commit at which it adopts the
  standard. Earlier commits and tags are exempt from these rules.
- **ADOPT-2**: Existing history MUST NOT be rewritten in order to comply.
- **ADOPT-3**: A project MUST record which version of the standard it follows.

## 9. Changes to this standard

This section is about this document, not about the projects that follow it.
The standard and the `development-standard` tool share one version number, which
follows VERSION-1 and VERSION-4.

- **CHANGE-1**: A change is breaking if a project that complies could stop
  complying without changing anything, or if updating the tool requires manual
  steps for the project to keep working. The rest are not:

  | Change | Breaking |
  |---|---|
  | Add a MUST or MUST NOT, or make one stricter | yes |
  | Turn a SHOULD or a MAY into a MUST | yes |
  | Remove or rename a command, option or setting of the tool | yes |
  | Add a SHOULD or a MAY, or relax a rule | no |
  | Clarify a rule without changing its meaning | no |
  | Make the tool detect violations of an existing rule | no |

- **CHANGE-2**: The commit of a breaking change MUST have a `BREAKING CHANGE:`
  footer that explains what projects have to do.
- **CHANGE-3**: Version `1.0.0` SHOULD wait until at least two projects of
  different kinds have made releases with the standard, and no breaking change
  is planned.
