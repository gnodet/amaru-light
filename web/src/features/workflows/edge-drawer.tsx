import { useState } from 'react'
import { Cable, Plus, Trash2 } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import type { EdgeOn, Graph, Op, Test, WorkflowEdge } from '@/lib/api/workflow-types'
import {
  EDGE_LABEL,
  conditionPaths,
  edgeKinds,
  parseValue,
  predicateRows,
  rowsPredicate,
  valueText,
  type TestRows,
} from '@/lib/workflows'
import { Drawer, Problems } from './drawer'
import { ChoiceField, TextField } from './form-bits'

const OPS: { value: Op; label: string }[] = [
  { value: 'eq', label: 'is' },
  { value: 'ne', label: 'is not' },
  { value: 'gt', label: 'is more than' },
  { value: 'lt', label: 'is less than' },
  { value: 'in', label: 'is one of' },
  { value: 'exists', label: 'was reported' },
]

function TestRow({
  test,
  paths,
  onChange,
  onRemove,
  readOnly,
  n,
}: {
  test: Test
  paths: string[]
  onChange: (test: Test) => void
  onRemove: () => void
  readOnly: boolean
  n: number
}) {
  const known = paths.includes(test.path)
  return (
    <div className="flex flex-col gap-2 rounded-md border border-border p-3">
      <div className="flex items-center gap-2">
        <Select
          value={test.path}
          onValueChange={(path) => onChange({ ...test, path })}
          disabled={readOnly}
        >
          <SelectTrigger
            aria-label={`Value tested by test ${n}`}
            className="min-w-0 flex-1 font-mono"
          >
            <SelectValue placeholder="Choose a value" />
          </SelectTrigger>
          <SelectContent>
            {!known && test.path ? <SelectItem value={test.path}>{test.path}</SelectItem> : null}
            {paths.map((p) => (
              <SelectItem key={p} value={p} className="font-mono">
                {p}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <Button
          size="icon-sm"
          variant="ghost"
          aria-label={`Remove test ${n}`}
          disabled={readOnly}
          onClick={onRemove}
        >
          <Trash2 />
        </Button>
      </div>
      <div className="flex items-center gap-2">
        <Select
          value={test.op}
          onValueChange={(op) => onChange({ ...test, op: op as Op })}
          disabled={readOnly}
        >
          <SelectTrigger aria-label={`Comparison of test ${n}`} className="w-36">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {OPS.map((o) => (
              <SelectItem key={o.value} value={o.value}>
                {o.label}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        {test.op === 'exists' ? null : (
          <Input
            aria-label={`Value of test ${n}`}
            className="font-mono"
            placeholder={test.op === 'in' ? 'a, b, c' : 'true, 3 or text'}
            defaultValue={valueText(test.value)}
            disabled={readOnly}
            onBlur={(e) => onChange({ ...test, value: parseValue(e.target.value, test.op) })}
          />
        )}
      </div>
    </div>
  )
}

export type ConditionMode = 'default' | 'predicate' | 'cel'

/** Which editor an edge opens in. A CEL edge keeps its mode even when the
 * expression is cleared to an empty string (`cel != null`), so the editor
 * does not vanish as the author types. */
export function conditionMode(edge: WorkflowEdge): ConditionMode {
  if (edge.cel != null) return 'cel'
  if (edge.when) return 'predicate'
  return 'default'
}

function PredicateEditor({
  edge,
  graph,
  onChange,
  readOnly,
}: {
  edge: WorkflowEdge
  graph: Graph
  onChange: (edge: WorkflowEdge) => void
  readOnly: boolean
}) {
  const rows = predicateRows(edge.when)
  if (!rows) {
    return (
      <p className="text-body-sm text-muted-foreground">
        This condition nests deeper than the editor shows. It runs as written.
      </p>
    )
  }
  const paths = conditionPaths(graph)
  const set = (next: TestRows) => onChange({ ...edge, when: rowsPredicate(next), cel: null })
  return (
    <div className="flex flex-col gap-3">
      {rows.tests.length > 1 ? (
        <ChoiceField
          label="Holds when"
          value={rows.mode}
          onChange={(mode) => set({ ...rows, mode })}
          disabled={readOnly}
          options={[
            { value: 'all', label: 'Every test holds' },
            { value: 'any', label: 'Any test holds' },
          ]}
        />
      ) : null}
      {rows.tests.map((t, i) => (
        <TestRow
          key={i}
          n={i + 1}
          test={t}
          paths={paths}
          readOnly={readOnly}
          onChange={(test) =>
            set({ ...rows, tests: rows.tests.map((x, j) => (j === i ? test : x)) })
          }
          onRemove={() => set({ ...rows, tests: rows.tests.filter((_, j) => j !== i) })}
        />
      ))}
      <Button
        size="sm"
        variant="ghost"
        className="self-start"
        disabled={readOnly}
        onClick={() =>
          set({ ...rows, tests: [...rows.tests, { path: paths[0] ?? '', op: 'eq', value: true }] })
        }
      >
        <Plus />
        Add a test
      </Button>
    </div>
  )
}

function CelEditor({
  edge,
  onChange,
  readOnly,
}: {
  edge: WorkflowEdge
  onChange: (edge: WorkflowEdge) => void
  readOnly: boolean
}) {
  return (
    <TextField
      label="CEL expression"
      value={edge.cel ?? ''}
      onChange={(cel) => onChange({ ...edge, cel, when: null })}
      disabled={readOnly}
      multiline
      mono
      placeholder='check.passed == true && steps["my-step"].verdict == "approve"'
      hint='A CEL expression. Step outputs are variables named after the step, or steps["id"] when the id contains hyphens.'
    />
  )
}

function ConditionEditor({
  edge,
  graph,
  onChange,
  readOnly,
}: {
  edge: WorkflowEdge
  graph: Graph
  onChange: (edge: WorkflowEdge) => void
  readOnly: boolean
}) {
  const [mode, setModeState] = useState<ConditionMode>(() => conditionMode(edge))
  const setMode = (m: ConditionMode) => {
    setModeState(m)
    if (m === 'default') onChange({ ...edge, when: null, cel: null })
    else if (m === 'cel') onChange({ ...edge, when: null, cel: edge.cel ?? '' })
    else onChange({ ...edge, cel: null })
  }
  return (
    <div className="flex flex-col gap-3">
      <ChoiceField
        label="Condition type"
        value={mode}
        onChange={setMode}
        disabled={readOnly}
        options={[
          { value: 'default', label: 'Default branch' },
          { value: 'predicate', label: 'Test conditions' },
          { value: 'cel', label: 'CEL expression' },
        ]}
        hint={
          mode === 'default'
            ? 'Taken when no other branch holds.'
            : mode === 'cel'
              ? 'A CEL expression evaluated against step outputs.'
              : 'Taken when the tests hold, in the order the branches were drawn.'
        }
      />
      {mode === 'predicate' ? (
        <PredicateEditor edge={edge} graph={graph} onChange={onChange} readOnly={readOnly} />
      ) : null}
      {mode === 'cel' ? <CelEditor edge={edge} onChange={onChange} readOnly={readOnly} /> : null}
    </div>
  )
}

/** A connection's properties: the outcome it follows and its condition. */
export function EdgeDrawer({
  edge,
  graph,
  issues,
  readOnly,
  onChange,
  onDelete,
  onClose,
}: {
  edge: WorkflowEdge
  graph: Graph
  issues: string[]
  readOnly: boolean
  onChange: (edge: WorkflowEdge) => void
  onDelete: () => void
  onClose: () => void
}) {
  const source = graph.nodes.find((n) => n.id === edge.from)
  const target = graph.nodes.find((n) => n.id === edge.to)
  const kinds = source ? edgeKinds(source.kind) : (['completed'] as EdgeOn[])
  return (
    <Drawer
      open
      onClose={onClose}
      icon={Cable}
      kicker="Connection"
      title={`${source?.name ?? edge.from} → ${target?.name ?? edge.to}`}
      description={edge.id}
      footer={
        readOnly ? null : (
          <Button size="sm" variant="destructive" className="ml-auto" onClick={onDelete}>
            <Trash2 />
            Delete connection
          </Button>
        )
      }
    >
      <Problems issues={issues} />
      <ChoiceField
        label="Follows"
        value={edge.on ?? 'completed'}
        onChange={(on) => onChange({ ...edge, on })}
        disabled={readOnly || kinds.length < 2}
        options={kinds.map((k) => ({ value: k, label: EDGE_LABEL[k] }))}
        hint={
          edge.on === 'handover'
            ? 'The agent may hand its work to this agent step, with its context.'
            : 'Which outcome of the step before takes this connection.'
        }
      />
      <TextField
        label="Label"
        value={edge.label ?? ''}
        onChange={(label) => onChange({ ...edge, label })}
        disabled={readOnly}
        hint="Shown on the canvas."
      />
      {source?.kind === 'condition' ? (
        <ConditionEditor edge={edge} graph={graph} onChange={onChange} readOnly={readOnly} />
      ) : null}
    </Drawer>
  )
}
