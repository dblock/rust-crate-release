# Upgrading

## 0.1.2 to 0.1.3

[#39](https://github.com/dblock/rust-crate-release/pull/39) adds opt-in GitHub-only releases without a Cargo archive or registry publisher. Existing CLI configurations continue to publish exact Cargo archives to crates.io by default.

### Optional SDK Publisher

`ReleaseComponents.publisher` is now optional. Existing constructor calls to `ReleaseWorkflow::new` are unchanged; direct assignments need `Some`.

Before:

```rust,ignore
workflow.components.publisher = publisher;
```

After:

```rust,ignore
workflow.components.publisher = Some(publisher);
```

For source-only releases, select private-package metadata with `CargoPackage::for_github_release(git_root, manifest)`, construct `ReleaseWorkflow::github`, and configure a GitHub host. The workspace must be inside that Git root. Do not install a dummy registry publisher. `artifact()` returns `None`; callers must handle that absence. The CLI reports null `archive` and `checksum`, plus the real recovery `bundle` path.

Version-qualified workspace/member path references now advance with the selected package. Use simple full versions with optional `=`, `^`, or `~` prefixes; replace complex requirements explicitly before releasing.

### Custom Hosts and Verification

Custom `ReleaseHost` implementations supporting source-only publication must implement `publish_source` and read-only `verify_source`; their defaults fail closed. Existing archive-hosting implementations are unchanged. GitHub-only release verification returns `Verification::Hosted { commit }` rather than an archive checksum, so exhaustive matches must handle this additional variant.

GitHub-only mode forbids `publish-command`, archive overrides, and disabled hosting. It does not configure credentials, repository protections, or permission to release. Binary packaging and product asset uploads are outside this change.
