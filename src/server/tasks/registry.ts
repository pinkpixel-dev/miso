import type { StudioTask } from '../../shared/types.ts';
import { findPackage, loadSpecs } from '../catalog/registry.ts';
import { cover, coverNoFsq, repaint, text2music } from './acestep.ts';
import { heartmula } from './heartmula.ts';
import { minimax } from './minimax.ts';
import { transcribe } from './muscriptor.ts';
import { separate } from './separate.ts';
import { stableAudio, stableAudioSfx } from './stableaudio.ts';
import { vevoSing, vevoSvc } from './vevo.ts';
import { yue2 } from './yue.ts';
import { rvc } from './voice.ts';
import type { ServerTaskKind, TaskDefinition, TaskParams } from './types.ts';

/**
 * What Miso can ask audio.cpp to do.
 *
 * One entry per task, and adding a model to an existing task is a data change
 * rather than a new screen. The entries themselves live one module per family,
 * beside the notes about what that family's routes actually do, because those
 * notes are long and they are what stops a field being added back on the
 * strength of the manual alone.
 *
 * This module is the map, the validation, and the package helpers. Everything
 * the rest of the server imports still comes from here, so the split changed no
 * caller.
 */

export type { ParamField, ParamValue, ServerTaskKind, TaskDefinition, TaskParams } from './types.ts';

/**
 * Order matters here. The project page lists its derived sections in registry
 * order, so this is also the order the tools appear in beside a take.
 */
const tasks = new Map<string, TaskDefinition>(
  [text2music, minimax, heartmula, yue2, stableAudio, stableAudioSfx, repaint, cover, coverNoFsq, separate, rvc, vevoSvc, vevoSing, transcribe].map(
    (task) => [
      task.id,
      task,
    ],
  ),
);

export function listTasks(): TaskDefinition[] {
  return [...tasks.values()];
}

export function findTask(id: string): TaskDefinition | undefined {
  return tasks.get(id);
}

export type ParamResult =
  | { ok: true; value: TaskParams }
  | { ok: false; error: string };

/**
 * Checks submitted params against a task's fields.
 *
 * Unknown keys are dropped rather than refused. A client a version ahead of the
 * service sends a field this build does not know, and dropping it generates a
 * slightly plainer track where refusing generates nothing at all.
 */
export function validateParams(task: TaskDefinition, raw: unknown): ParamResult {
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
    return { ok: false, error: 'Parameters must be an object' };
  }

  const input = raw as Record<string, unknown>;
  const value: TaskParams = {};

  for (const field of task.fields) {
    const given = input[field.name];

    if (given === undefined || given === null || given === '') {
      if (field.required) return { ok: false, error: `${field.label} is required` };
      if (field.default !== undefined) value[field.name] = field.default;
      continue;
    }

    if (field.kind === 'number') {
      const parsed = typeof given === 'number' ? given : Number(given);
      if (!Number.isFinite(parsed)) {
        return { ok: false, error: `${field.label} must be a number` };
      }
      if (field.min !== undefined && parsed < field.min) {
        return { ok: false, error: `${field.label} cannot be below ${field.min}` };
      }
      if (field.max !== undefined && parsed > field.max) {
        return { ok: false, error: `${field.label} cannot be above ${field.max}` };
      }
      value[field.name] = parsed;
      continue;
    }

    if (typeof given !== 'string') {
      return { ok: false, error: `${field.label} must be text` };
    }

    // A choice is checked here rather than at the backend, which refuses an
    // unknown RVC voice only after the job has queued and the weights have
    // loaded. The list is four entries long and this costs nothing.
    if (field.kind === 'choice' && field.values !== undefined) {
      if (!field.values.some((option) => option.value === given)) {
        const names = field.values.map((option) => option.value).join(', ');
        return { ok: false, error: `${field.label} must be one of: ${names}` };
      }
    }

    value[field.name] = given;
  }

  // Only once every field is known good, so a cross-field message never talks
  // about a value that was never valid on its own.
  const across = task.validate?.(value);
  if (across !== undefined) return { ok: false, error: across };

  return { ok: true, value };
}

/**
 * The families a task runs on, however it spelled them.
 *
 * `family` is one string on every generation task and a list on separation.
 * Both spellings are answered here so no task module has to care.
 */
/**
 * The runtime task kind to register this task's model under.
 *
 * Almost every task names one and it never varies. `generate.sing` works it out
 * from whether a melody was staged, because Vevo2 keeps the two routes it needs
 * under different kinds. Called after staging and before loading, so the
 * registration matches the route the request is about to name.
 */
export function serverTaskOf(
  task: TaskDefinition,
  staged: Record<string, string>,
): ServerTaskKind {
  return typeof task.serverTask === 'function' ? task.serverTask(staged) : task.serverTask;
}

/**
 * Whether this role has to be present for the task to run.
 *
 * Everything in `inputRoles` is required unless the task says otherwise, so a
 * task that forgets to declare an optional role gets the safe answer.
 */
export function roleIsRequired(task: TaskDefinition, role: string): boolean {
  return !(task.optionalInputRoles ?? []).includes(role);
}

export function familiesOf(task: TaskDefinition): string[] {
  return Array.isArray(task.family) ? task.family : [task.family];
}

/**
 * The families a task needs, as a sentence fragment for a refusal.
 *
 * "needs a htdemucs, bs_roformer or mel_band_roformer model" rather than a bare
 * array printed into a message.
 */
export function familyList(task: TaskDefinition): string {
  const families = familiesOf(task);
  if (families.length <= 1) return families[0] ?? '';
  return `${families.slice(0, -1).join(', ')} or ${families[families.length - 1]}`;
}

/** Whether a catalog package can run this task: a family match, then the task's own say. */
export function packageRunsTask(task: TaskDefinition, packageId: string): boolean {
  const family = findPackage(packageId)?.spec.family;
  if (family === undefined || !familiesOf(task).includes(family)) return false;
  return task.acceptsPackage?.(packageId) ?? true;
}

/**
 * Every package this task can run on, by id.
 *
 * Sent to the browser so the studio's precision list holds the same packages
 * the service would accept, rather than the whole family and a rejection after
 * the fact.
 */
export function taskPackageIds(task: TaskDefinition): string[] {
  const families = familiesOf(task);

  return loadSpecs()
    .filter((spec) => families.includes(spec.family))
    .flatMap((spec) => spec.packages)
    .map((pkg) => pkg.id)
    .filter((id) => task.acceptsPackage?.(id) ?? true);
}

/** Public task definitions shared by the HTTP route and the Rust snapshot. */
export function studioTasks(): StudioTask[] {
  return listTasks().map((task) => ({
    id: task.id,
    guidedPrompt: task.guidedPrompt ?? true,
    surface: task.surface,
    label: task.label,
    shortLabel: task.shortLabel,
    summary: task.summary,
    families: familiesOf(task),
    vocals: task.vocals,
    packageIds: taskPackageIds(task),
    inputRoles: task.inputRoles,
    inputRoleLabels: task.inputRoleLabels,
    optionalInputRoles: task.optionalInputRoles,
    fields: task.fields,
  }));
}
