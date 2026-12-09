// src/lib/orca.ts
//
// Orca automation for `wt agent`/`wt create` when `ide` is "orca". Unlike the
// Zed path (which drives the editor's task runner + a keystroke), Orca exposes
// a CLI: we create the worktree ourselves with plain git, register the repo
// with `orca repo add`, then start the agent with `orca agent launch` (Orca
// builds the agent command line from its own settings), or open a plain
// interactive shell with `orca terminal create` when opening without an agent.
import { spawn } from 'node:child_process';
import * as clack from '@clack/prompts';
import { isInteractive } from './interactive.js';

// ---------------------------------------------------------------------------
// Pure functions (no I/O) — unit-tested directly.
// ---------------------------------------------------------------------------

/**
 * Build the agent command line `<agentCommand> '<prompt>'`, injecting
 * `--permission-mode <mode>` and `--model <model>` and single-quoting the prompt.
 * The Zed path wraps it in a `.zed/tasks.json` task (see `buildAgentTask`).
 *
 * When a mode is provided, `--permission-mode <mode>` is injected, removing any
 * existing `--permission-mode` flag from `agentCommand` first to avoid
 * duplicates.
 *
 * When a model is provided (non-empty string), `--model <model>` is injected,
 * removing any existing `--model` flag first to avoid duplicates.
 *
 * When `appendPrompt` is false, the prompt is NOT appended/quoted — the caller
 * has already placed it inside `agentCommand` (e.g. via a `{{prompt}}`
 * template), so appending it again would emit it twice.
 */
export function buildAgentCommandLine(
  agentCommand: string,
  prompt: string,
  mode?: string,
  appendPrompt = true,
  model?: string,
): string {
  let finalCommand = agentCommand;

  // Only modify the command if a mode is explicitly provided.
  if (mode) {
    // Remove any existing --permission-mode flag to avoid duplicates.
    const baseCommand = finalCommand
      .replace(/--permission-mode\s+\S+/g, '')
      .replace(/\s+/g, ' ')
      .trim();
    finalCommand = `${baseCommand} --permission-mode ${mode}`.trim();
  }

  // Only modify the command if a model is explicitly provided (non-empty).
  if (model) {
    // Remove any existing --model flag to avoid duplicates.
    const baseCommand = finalCommand
      .replace(/--model\s+\S+/g, '')
      .replace(/\s+/g, ' ')
      .trim();
    finalCommand = `${baseCommand} --model ${model}`.trim();
  }

  return appendPrompt
    ? `${finalCommand} '${prompt.replace(/'/g, "'\\''")}'`
    : finalCommand;
}

/**
 * `orca status --json` argv — the runtime probe. Single source of truth: both
 * `buildOrcaCommands` (launch) and `stopOrcaWorktree` (teardown) use it, so a
 * future flag change can't make the two paths drift.
 */
const STATUS_ARGS = ['status', '--json'];

/** Where `orca agent launch` opens the agent: Orca's chat UI or a terminal. */
export const ORCA_SURFACES = ['terminal', 'chat'] as const;
export type OrcaSurface = (typeof ORCA_SURFACES)[number];

export const isOrcaSurface = (value: string): value is OrcaSurface =>
  ORCA_SURFACES.includes(value as OrcaSurface);

/** What `orca agent launch` starts: Orca builds the agent CLI itself. */
export interface OrcaAgentLaunch {
  /** Orca agent id, as `orca agent installed` lists it (e.g. `claude`). */
  agent: string;
  prompt: string;
  /** Provider model id; omitted when empty (Orca's default applies). */
  model?: string;
  surface: OrcaSurface;
}

/** The `orca` invocations a launch needs, as argv arrays (no shell). */
export interface OrcaCommands {
  /** `orca status --json` — probe the runtime before doing anything. */
  status: string[];
  /** `orca open --json` — launch Orca and wait for the runtime to come up. */
  open: string[];
  /** `orca repo add --path <repoRoot> --json` — idempotent registration. */
  repoAdd: string[];
  /** `orca agent launch …` (agent) or `orca terminal create …` (plain open). */
  launch: string[];
}

/**
 * Build the argv arrays for the Orca launch flow. With `agent`, the launch is
 * `orca agent launch`: Orca builds the agent command line from its own
 * per-agent settings, so only the agent id, prompt, model and surface come
 * from `wt`. Without it, the launch opens a plain interactive shell in the
 * worktree (`terminal create`, the non-agent `wt create` path) labelled with
 * `title`. The worktree is addressed by absolute path via the `path:` selector,
 * so it works on a worktree we created with plain git.
 *
 * `focus` adds `--focus` to `agent launch`, which reveals a chat or a terminal.
 * `terminal create` never gets it: its `--focus` reliably timed out ("waiting
 * for terminal handle"), so that caller reveals the tab afterwards with
 * `terminal switch` (see `buildSwitchCommand`).
 */
export function buildOrcaCommands(opts: {
  repoRoot: string;
  worktreePath: string;
  agent?: OrcaAgentLaunch;
  title?: string;
  focus?: boolean;
}): OrcaCommands {
  const { repoRoot, worktreePath, agent, title, focus } = opts;
  const worktree = ['--worktree', `path:${worktreePath}`];
  let launch: string[];
  if (agent) {
    launch = ['agent', 'launch', '--agent', agent.agent, ...worktree];
    launch.push('--surface', agent.surface, '--prompt', agent.prompt);
    if (agent.model) launch.push('--model', agent.model);
    if (focus) launch.push('--focus');
  } else {
    launch = ['terminal', 'create', ...worktree];
    if (title) launch.push('--title', title);
  }
  launch.push('--json');
  return {
    status: [...STATUS_ARGS],
    open: ['open', '--json'],
    repoAdd: ['repo', 'add', '--path', repoRoot, '--json'],
    launch,
  };
}

/** `orca terminal switch --terminal <handle> --json` — bring the tab forward. */
export function buildSwitchCommand(handle: string): string[] {
  return ['terminal', 'switch', '--terminal', handle, '--json'];
}

/**
 * `orca terminal stop --worktree path:<abs> --json` — stop the agent and close
 * the terminal attached to that worktree. Addressed by path (not by the
 * ephemeral terminal handle, which we never persist), so it works at teardown
 * time. Orca answers `ok: false` / `selector_not_found` (exit 0) for a worktree
 * it never saw — a harmless no-op.
 */
export function buildStopCommand(worktreePath: string): string[] {
  return ['terminal', 'stop', '--worktree', `path:${worktreePath}`, '--json'];
}

/**
 * Pull the runtime-issued terminal handle out of `orca terminal create --json`
 * output (`result.terminal.handle`). Returns null if the output isn't valid
 * JSON or has no handle — the caller then just skips the focus step.
 */
export function parseTerminalHandle(createStdout: string): string | null {
  try {
    const parsed = JSON.parse(createStdout) as {
      result?: { terminal?: { handle?: unknown } };
    };
    const handle = parsed.result?.terminal?.handle;
    return typeof handle === 'string' && handle ? handle : null;
  } catch {
    return null;
  }
}

/**
 * Whether `orca status --json` output reports the runtime as reachable. Fails
 * closed (false) on any parse error or an unexpected shape — a not-reachable
 * result and unparseable output are treated the same (runtime unavailable).
 */
export function isRuntimeReachable(statusStdout: string): boolean {
  try {
    const parsed = JSON.parse(statusStdout) as {
      result?: { runtime?: { reachable?: boolean } };
    };
    return parsed.result?.runtime?.reachable === true;
  } catch {
    return false;
  }
}

/**
 * Whether an `orca … --json` result counts as success. A command succeeds only
 * when it exits 0 **and** its JSON payload has `ok === true`. When the payload
 * explicitly says `ok: false` it's a failure even on exit 0; when the output
 * isn't valid JSON or has no boolean `ok`, we fall back to the exit code (so an
 * unexpected-but-zero-exit response is still treated as success rather than
 * hard-failing on shape).
 */
export function isOrcaSuccess(result: OrcaResult): boolean {
  if (result.code !== 0) return false;
  try {
    const parsed = JSON.parse(result.stdout) as { ok?: unknown };
    if (typeof parsed.ok === 'boolean') return parsed.ok;
  } catch {
    // fall through to the exit-code result
  }
  return true;
}

/**
 * Pull `error.code` and `error.message` out of an `orca … --json` failure.
 * Orca reports the reason in its stdout payload and leaves stderr empty, so
 * without this the user only ever sees a bare "failed". Returns empty strings
 * when the output isn't the expected JSON shape.
 */
export function parseOrcaError(result: OrcaResult): {
  code: string;
  message: string;
  recovery: string;
} {
  try {
    const parsed = JSON.parse(result.stdout) as {
      error?: {
        code?: unknown;
        message?: unknown;
        data?: { recoveryCommand?: unknown; operationId?: unknown };
      };
    };
    const { code, message, data } = parsed.error ?? {};
    return {
      code: typeof code === 'string' ? code : '',
      message: typeof message === 'string' ? message : '',
      recovery: recoveryOf(data?.recoveryCommand, data?.operationId),
    };
  } catch {
    return { code: '', message: '', recovery: '' };
  }
}

/** Quote one argument for a POSIX shell, so a pasted command keeps its words. */
function shellQuote(arg: string): string {
  return /^[\w@%+=:,./-]+$/.test(arg) ? arg : `'${arg.replace(/'/g, "'\\''")}'`;
}

/**
 * The command that safely retries a launch whose reply was lost. Orca sends it
 * as `recoveryCommand` (an argv array, or a string) next to the `operationId`;
 * with only the id, point at `--retry-launch`. Empty when there is neither.
 */
function recoveryOf(command: unknown, operationId: unknown): string {
  if (Array.isArray(command) && command.every((a) => typeof a === 'string')) {
    return command.map(shellQuote).join(' ');
  }
  if (typeof command === 'string' && command.trim()) return command.trim();
  return typeof operationId === 'string' && operationId
    ? `the same command with --retry-launch ${operationId}`
    : '';
}

/**
 * Whether an `orca … --json` failure means Orca can't see the worktree. `wt`
 * creates its worktrees with plain git, and a repo with *external-worktree
 * visibility* off (the default for repos added before Orca 1.4 grandfathered
 * the setting) ignores every worktree Orca didn't create itself.
 *
 * Only `selector_not_found` counts: the `--worktree path:<abs>` selector
 * missed, so nothing started and a retry is safe. Any other failure, such as a
 * handle timeout, may have started the agent already, and `agent launch` says
 * never to retry those as a fresh launch.
 *
 * Fails closed (false) on non-JSON output or any other error shape.
 */
export function isWorktreeInvisible(result: OrcaResult): boolean {
  return parseOrcaError(result).code === 'selector_not_found';
}

/**
 * Detail suffix for a failure line: Orca's own `error.message` when it has one,
 * else stderr. Empty string when neither says anything.
 */
function failureDetail(result: OrcaResult): string {
  const { code, message } = parseOrcaError(result);
  // Orca sometimes repeats the code as the message: show it once.
  const detail = (message !== code && message) || result.stderr.trim();
  if (!detail) return code ? ` (${code})` : '';
  return code ? `: ${detail} (${code})` : `: ${detail}`;
}

/**
 * Hint shown after a launch fails because Orca can't see the worktree. It
 * names the likely cause and the fix, without claiming it is the cause.
 */
export const WORKTREE_INVISIBLE_HINT =
  "  Orca can't see this worktree. wt creates worktrees with plain git, and\n" +
  '  Orca ignores them in a repo whose external-worktree visibility is off.\n' +
  "  Fix: in Orca, open this repo's settings and enable showing its external\n" +
  '  worktrees, then retry. No CLI or config file sets it: Orca rewrites its\n' +
  '  state file from memory.';

// ---------------------------------------------------------------------------
// Side-effecting wrappers (thin; runner + sleep injectable for tests).
// ---------------------------------------------------------------------------

/** Raw result of running an `orca` subcommand. */
export interface OrcaResult {
  /** Exit code; null when the process could not be spawned (e.g. ENOENT). */
  code: number | null;
  stdout: string;
  stderr: string;
}

/** Runs `orca <args…>` and resolves its exit code + captured output. */
export type OrcaRunner = (args: string[]) => Promise<OrcaResult>;

/** Suspends for `ms` — injectable so tests don't actually wait. */
export type Sleeper = (ms: number) => Promise<void>;

/**
 * Ask the user whether to retry after a fixable launch failure
 * (external-worktree visibility off). Returns true to retry. Injectable so
 * tests don't touch a real prompt; the default (`defaultConfirmRetry`) is
 * TTY-gated, so a non-interactive caller (the daemon) never prompts and just
 * gives up.
 */
export type RetryConfirm = () => Promise<boolean>;

/** Delay between `orca status` polls while waiting for the runtime to come up. */
const RUNTIME_POLL_DELAY_MS = 500;
/** Bounded number of `orca status` polls after launching Orca (~3s total). */
const RUNTIME_POLL_ATTEMPTS = 6;

/**
 * Wall-clock bound on each `orca` call made by `stopOrcaWorktree`. Teardown is
 * silent, so a wedged runtime would otherwise hang `deleteWorktree` forever
 * (once per worktree during `wt prune`). Deliberately NOT applied to the launch
 * path, where `orca open` legitimately takes a while.
 */
const STOP_TIMEOUT_MS = 5_000;

/**
 * Spawn `orca` with the given args, capturing stdout/stderr. When `timeoutMs` is
 * given the call is hard-bounded: on expiry the child's whole process group is
 * killed and we resolve immediately with a null exit code — which every caller
 * already treats as "give up quietly".
 *
 * Three details make the bound real, and none is optional:
 * - `spawn`'s own `timeout` option is NOT enough. `orca` is a bash wrapper that
 *   runs the real binary as a child, so SIGTERM-ing the wrapper leaves that
 *   grandchild alive holding our stdout pipe open — `close` (which we resolve
 *   on) then fires only when the grandchild finally exits. Hence `detached`, so
 *   the child leads its own process group and `kill(-pid)` reaps the whole tree.
 * - We resolve from the timer rather than waiting for the ensuing `close`, so
 *   even a kill that fails cannot leave the caller hanging past the bound.
 * - On expiry we also drop the inherited pipes and `unref` the child, which
 *   bounds the *process*, not just the promise. A descendant that escaped the
 *   process group (`setsid`/`setpgid`) survives `kill(-pid)` and keeps our
 *   stdout/stderr handles — and hence Node's event loop — alive well past the
 *   deadline, leaving `wt` hung after it has already printed its output.
 */
function defaultRunner(
  args: string[],
  timeoutMs?: number,
): Promise<OrcaResult> {
  return new Promise((resolve) => {
    // A non-positive/absent timeout means unbounded: no timer, and therefore no
    // reason to detach (an undetached child dies with us; a detached one with no
    // timer would never be killed).
    const bound =
      timeoutMs !== undefined && timeoutMs > 0 ? timeoutMs : undefined;
    const child = spawn('orca', args, {
      stdio: ['ignore', 'pipe', 'pipe'],
      detached: bound !== undefined,
    });
    let stdout = '';
    let stderr = '';
    let settled = false;
    let timer: NodeJS.Timeout | undefined;
    const finish = (result: OrcaResult) => {
      if (settled) return;
      settled = true;
      if (timer) clearTimeout(timer);
      resolve(result);
    };
    if (bound !== undefined) {
      timer = setTimeout(() => {
        if (child.pid) {
          // Negative pid ⇒ the process group (wrapper + real orca binary).
          try {
            process.kill(-child.pid, 'SIGKILL');
          } catch {
            // Already gone; nothing to reap.
          }
        }
        // Release the pipes an escaped descendant may still hold, so the event
        // loop can drain even when the kill missed something.
        child.stdout?.destroy();
        child.stderr?.destroy();
        child.unref();
        finish({ code: null, stdout, stderr });
      }, bound);
    }

    child.stdout?.on('data', (d) => {
      stdout += d.toString();
    });
    child.stderr?.on('data', (d) => {
      stderr += d.toString();
    });
    // ENOENT (orca not installed) surfaces here — resolve with code null so the
    // caller reports it rather than the process crashing.
    child.on('error', (err) =>
      finish({ code: null, stdout, stderr: err.message }),
    );
    child.on('close', (code) => finish({ code, stdout, stderr }));
  });
}

const defaultSleep: Sleeper = (ms) =>
  new Promise((resolve) => setTimeout(resolve, ms));

/**
 * Default retry prompt for the invisible-worktree path. Interactivity-gated:
 * with nobody to answer (the daemon, a piped run) it returns false so
 * the flow reports the hint and gives up rather than blocking on a prompt that
 * can't be answered. Otherwise it asks the user to confirm they've enabled the
 * repo's external-worktree visibility in Orca, and retries on yes.
 */
const defaultConfirmRetry: RetryConfirm = async () => {
  if (!isInteractive()) return false;
  const proceed = await clack.confirm({
    message:
      'Enabled external-worktree visibility for this repo in Orca? Retry?',
  });
  return !clack.isCancel(proceed) && proceed === true;
};

/** True when a `status` result shows the runtime reachable (exit 0 + reachable). */
function statusReachable(status: OrcaResult): boolean {
  return status.code === 0 && isRuntimeReachable(status.stdout);
}

/**
 * Ensure the Orca runtime is reachable, launching it if not. Probes `orca
 * status`; if the runtime is down it runs `orca open` (which itself waits for
 * the runtime) and then polls `orca status` a bounded number of times. Returns
 * true once reachable, false (after reporting) if orca can't be spawned or the
 * runtime never comes up within the timeout.
 */
async function ensureRuntime(
  cmds: OrcaCommands,
  runner: OrcaRunner,
  report: (msg: string) => void,
  sleep: Sleeper,
): Promise<boolean> {
  const status = await runner(cmds.status);
  // code null ⇒ orca could not be spawned at all (not installed / ENOENT).
  if (status.code === null) {
    reportSpawnFailure(status, report);
    return false;
  }
  if (statusReachable(status)) return true;

  // Runtime is down — launch Orca and wait for it to become reachable.
  report('⚠ Orca runtime is not running — launching Orca…');
  const opened = await runner(cmds.open);
  if (opened.code === null) {
    reportSpawnFailure(opened, report);
    return false;
  }

  for (let attempt = 0; attempt < RUNTIME_POLL_ATTEMPTS; attempt++) {
    const probe = await runner(cmds.status);
    if (statusReachable(probe)) return true;
    // Don't sleep after the final probe — the give-up path would otherwise wait
    // a whole extra delay before reporting.
    if (attempt < RUNTIME_POLL_ATTEMPTS - 1) await sleep(RUNTIME_POLL_DELAY_MS);
  }

  report(
    '⚠ Orca runtime did not become ready. Open Orca (or run `orca open`), then retry.',
  );
  return false;
}

function reportSpawnFailure(
  result: OrcaResult,
  report: (msg: string) => void,
): void {
  report(
    `✗ Could not run orca (is it installed and on your PATH?)${result.stderr ? `: ${result.stderr.trim()}` : ''}`,
  );
}

/**
 * Run the ensure-runtime → repo add → launch sequence, reporting only
 * the failure paths (the caller prints the success line so "agent started" vs.
 * "opened" reads correctly). Returns true only when the launch succeeds
 * (exit 0 **and** `ok: true`, per `isOrcaSuccess`).
 *
 * When `focus` is set (interactive `terminal create` runs), the created tab is
 * revealed with a best-effort `terminal switch` — a failed/absent switch never
 * fails the launch (the terminal is already created and running).
 *
 * A launch failure that means Orca can't see the plain-git worktree
 * (external-worktree visibility off) is fixable in
 * Orca's UI, so `confirmRetry` guides the user and re-runs the launch until it
 * works or they decline. `confirmRetry` returns false for a non-interactive
 * caller (the daemon), so batch dispatch just reports the hint and gives up.
 */
async function runOrcaFlow(
  cmds: OrcaCommands,
  runner: OrcaRunner,
  report: (msg: string) => void,
  sleep: Sleeper,
  focus: boolean,
  confirmRetry: RetryConfirm,
): Promise<boolean> {
  if (!(await ensureRuntime(cmds, runner, report, sleep))) return false;

  const added = await runner(cmds.repoAdd);
  if (!isOrcaSuccess(added)) {
    report(`✗ orca repo add failed${failureDetail(added)}.`);
    return false;
  }

  const label = `orca ${cmds.launch[0]} ${cmds.launch[1]}`;
  let term = await runner(cmds.launch);
  // Guide-and-retry the fixable case: the worktree is invisible to Orca. Each
  // round prints Orca's own reason, then the hint; a declined/non-TTY confirm
  // ends here.
  while (!isOrcaSuccess(term) && isWorktreeInvisible(term)) {
    report(`✗ ${label} failed${failureDetail(term)}.`);
    report(WORKTREE_INVISIBLE_HINT);
    if (!(await confirmRetry())) return false;
    term = await runner(cmds.launch);
  }
  if (!isOrcaSuccess(term)) {
    report(`✗ ${label} failed${failureDetail(term)}.`);
    // A lost reply may have started the agent already: a fresh launch could
    // start a second one, so print Orca's safe retry instead.
    const { recovery } = parseOrcaError(term);
    if (recovery) report(`  To retry safely, run ${recovery}`);
    return false;
  }

  // Reveal the new tab (interactive runs only). Best-effort: the `--focus` flag
  // timed out on `terminal create`, so switch afterwards
  // using the runtime handle; if it isn't present or the switch fails, the
  // terminal still exists — focus is cosmetic, so we don't fail the launch.
  if (focus) {
    const handle = parseTerminalHandle(term.stdout);
    if (handle) await runner(buildSwitchCommand(handle));
  }
  return true;
}

/** Shared shape for the two launch entry points. */
interface OrcaLaunchBase {
  repoRoot: string;
  worktreePath: string;
  title?: string;
  /** Reveal the new chat or terminal in Orca (interactive runs). */
  focus?: boolean;
  runner?: OrcaRunner;
  report?: (msg: string) => void;
  /** Injectable delay for the runtime-launch poll (tests pass a no-op). */
  sleep?: Sleeper;
  /** Injectable retry prompt for the invisible-worktree path (tests stub it). */
  confirmRetry?: RetryConfirm;
}

/**
 * Register the repo with Orca and open the worktree in a plain interactive
 * terminal (no agent) — the `wt create --ide orca` path. Returns true when the
 * terminal was created.
 */
export function openWorktreeInOrca(opts: OrcaLaunchBase): Promise<boolean> {
  const {
    repoRoot,
    worktreePath,
    title,
    focus,
    runner = defaultRunner,
    sleep = defaultSleep,
    confirmRetry = defaultConfirmRetry,
  } = opts;
  const report = opts.report ?? ((m) => console.log(m));
  return runOrcaFlow(
    buildOrcaCommands({ repoRoot, worktreePath, title }),
    runner,
    report,
    sleep,
    focus ?? false,
    confirmRetry,
  );
}

/**
 * Register the repo with Orca and start the agent with `orca agent launch` —
 * the `wt agent --ide orca` path. Orca builds the agent command line from its
 * own per-agent settings, so `wt`'s `agent_command` flags do not apply.
 * Returns true only when the launch succeeds (the agent actually started).
 */
export function startAgentInOrca(
  opts: OrcaLaunchBase & { agent: OrcaAgentLaunch },
): Promise<boolean> {
  const {
    repoRoot,
    worktreePath,
    agent,
    focus,
    runner = defaultRunner,
    sleep = defaultSleep,
    confirmRetry = defaultConfirmRetry,
  } = opts;
  const report = opts.report ?? ((m) => console.log(m));
  return runOrcaFlow(
    buildOrcaCommands({ repoRoot, worktreePath, agent, focus }),
    runner,
    report,
    sleep,
    // `agent launch --focus` already reveals it: no `terminal switch` after.
    false,
    confirmRetry,
  );
}

/**
 * Best-effort teardown: stop the agent and close the Orca terminal attached to
 * `worktreePath`, before the worktree directory goes away. Called for **every**
 * worktree deletion (`wt prune` and the TUI `D` key) — `ide` is not persisted
 * per worktree, so there is nothing to gate on.
 *
 * It is deliberately silent and never throws:
 * - It only **probes** the runtime (`orca status`) and returns immediately when
 *   it isn't reachable. A teardown must never boot Orca, and a runtime that's
 *   down has no live terminals to stop anyway.
 * - `orca` missing from PATH (ENOENT), a non-zero exit, and a `selector_not_found`
 *   result (the normal case for a Zed worktree Orca never saw) are all
 *   swallowed — none of them is an error worth showing the user.
 * - Each call is bounded by `STOP_TIMEOUT_MS`: a wedged runtime gets its child
 *   killed and the killed exit (null code) reads as "runtime unavailable", so
 *   the deletion proceeds instead of hanging.
 */
export async function stopOrcaWorktree(opts: {
  worktreePath: string;
  runner?: OrcaRunner;
}): Promise<void> {
  const {
    worktreePath,
    runner = (args: string[]) => defaultRunner(args, STOP_TIMEOUT_MS),
  } = opts;
  try {
    const status = await runner([...STATUS_ARGS]);
    if (!statusReachable(status)) return;
    await runner(buildStopCommand(worktreePath));
  } catch {
    // Orca must never block or fail a worktree deletion.
  }
}
