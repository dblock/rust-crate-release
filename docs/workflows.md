# Typed Workflows

## Compose Steps

Implement `Step<Input>` and compose steps with `Workflow::start().then(...)`:

```rust
use rust_crate_release::{execution::ExecutionContext, Result, Step, Workflow};

struct Length;

impl Step<String> for Length {
    type Output = usize;

    fn id(&self) -> &str {
        "length"
    }

    fn run(&self, input: String, _: &ExecutionContext) -> Result<usize> {
        Ok(input.len())
    }
}

fn main() -> Result {
    let workflow = Workflow::start().then(Length)?;
    assert_eq!(workflow.run("crate".to_owned())?, 5);
    Ok(())
}
```

Step IDs must be unique and not empty. Types that do not fit do not compile. Steps run in order and are never retried. A workflow can run again, with a fresh history. If you replace providers or leave out checks, release safety is up to you.

## Observe Execution

Pass `WorkflowObserver` values in `RunOptions` to `run_with`. They get read-only snapshots before and after each step. A missing step is unknown, not skipped. All failure observers run, and their errors do not replace the original one. An observer error stops later steps.

## Register Typed Hooks

Add hooks with `LifecycleHooks::default().with(hook)`, then `wrap(step)` before composing. Before and after hooks run in the order you added them. A hook error stops the run and names the step, the hook and whether it ran before or after. Hooks are trusted code. See [Custom Hooks](releases.md#custom-hooks) for release hooks.

## Select an Execution Provider

`LocalExecutionProvider` writes to stderr. `GitHubExecutionProvider` also writes the step summary, and accepts only a `workflow_dispatch` on the default branch unless a `workflow_run` is explicitly allowed. `execution_provider(default_branch)` picks GitHub when `GITHUB_ACTIONS=true`. Neither selects a registry, signs in or publishes.
