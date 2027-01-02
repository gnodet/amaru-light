import { Flag, Trash2 } from 'lucide-react'
import { AgentSelect } from '@/features/agent-select'
import { Button } from '@/components/ui/button'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import type { AgentOption } from '@/lib/api/types'
import type {
  AgentNode,
  Contract,
  HumanNode,
  ImplementContract,
  SystemAction,
  SystemNode,
  WorkflowEdge,
  WorkflowNode,
} from '@/lib/api/workflow-types'
import { EDGE_LABEL, KIND_LABEL, SYSTEM_LABEL, withAction, withContract } from '@/lib/workflows'
import { Drawer, Problems } from './drawer'
import { FieldList } from './field-list'
import { ChoiceField, LinesField, NumberField, Row, TextField } from './form-bits'
import { PluginFields } from './plugin-fields'
import { KIND_ICON } from './step-node'

const SYSTEM_ACTIONS = Object.keys(SYSTEM_LABEL) as SystemAction[]

/**
 * The actions a step may take. Waiting for a message is offered only on the
 * step that has it already: only discussions run such a workflow, on the
 * built-in Discuss workflow, and a project cannot assign one.
 */
function systemActions(current: SystemAction): SystemAction[] {
  return SYSTEM_ACTIONS.filter((a) => a !== 'await_guidance' || a === current)
}

interface Props<N extends WorkflowNode = WorkflowNode> {
  node: N
  onChange: (node: N) => void
  readOnly: boolean
}

function ContractTab({ node, onChange, readOnly }: Props<AgentNode>) {
  const contract = node.contract ?? {}
  const set = (next: Partial<Contract>) => onChange({ ...node, contract: { ...contract, ...next } })
  return (
    <>
      <TextField
        label="Objective"
        multiline
        value={contract.objective ?? ''}
        onChange={(objective) => set({ objective })}
        disabled={readOnly}
        hint="What the agent must achieve. It decides how."
      />
      <TextField
        label="Scope"
        multiline
        value={contract.scope ?? ''}
        onChange={(scope) => set({ scope })}
        disabled={readOnly}
      />
      <TextField
        label="Context"
        multiline
        value={contract.context ?? ''}
        onChange={(context) => set({ context })}
        disabled={readOnly}
      />
      <LinesField
        label="Constraints"
        value={contract.constraints}
        onChange={(constraints) => set({ constraints })}
        disabled={readOnly}
      />
      <LinesField
        label="Expected artifacts"
        value={contract.artifacts}
        onChange={(artifacts) => set({ artifacts })}
        disabled={readOnly}
      />
      <LinesField
        label="Done when"
        value={contract.criteria}
        onChange={(criteria) => set({ criteria })}
        disabled={readOnly}
      />
      <LinesField
        label="Stop and report when"
        value={contract.stop}
        onChange={(stop) => set({ stop })}
        disabled={readOnly}
      />
      <LinesField
        label="Hand over when"
        value={contract.handover}
        onChange={(handover) => set({ handover })}
        disabled={readOnly}
        hint="One per line. Draw a Handover connection to the agent step that takes over."
      />
    </>
  )
}

/** An implement step's own boundaries; the built-in prompt covers the rest. */
function ImplementFields({ node, onChange, readOnly }: Props<SystemNode>) {
  const set = (next: ImplementContract) =>
    onChange(withContract(node, { ...node.contract, ...next }))
  return (
    <>
      <TextField
        label="Scope"
        multiline
        value={node.contract?.scope ?? ''}
        onChange={(scope) => set({ scope })}
        disabled={readOnly}
        hint="Added to the built-in prompt, which already has the issue."
      />
      <LinesField
        label="Constraints"
        value={node.contract?.constraints}
        onChange={(constraints) => set({ constraints })}
        disabled={readOnly}
      />
      <LinesField
        label="Done when"
        value={node.contract?.criteria}
        onChange={(criteria) => set({ criteria })}
        disabled={readOnly}
      />
    </>
  )
}

function ExecutionTab({
  node,
  onChange,
  readOnly,
  agents,
}: Props<AgentNode> & { agents: AgentOption[] }) {
  return (
    <>
      <Row label="Agent" id="node-agent" hint="A profile or runtime; by default the ticket's.">
        <AgentSelect
          id="node-agent"
          options={agents}
          value={node.agent ?? ''}
          onChange={(agent) => onChange({ ...node, agent })}
          label="Agent of the step"
          defaultLabel="Ticket agent"
          disabled={readOnly}
        />
      </Row>
      <ChoiceField
        label="Session"
        value={node.session ?? 'continue'}
        onChange={(session) => onChange({ ...node, session })}
        disabled={readOnly}
        options={[
          { value: 'continue', label: 'Continue', description: 'Remembers earlier steps' },
          { value: 'fresh', label: 'Fresh', description: 'Sees only its contract' },
        ]}
      />
      <NumberField
        label="Attempts"
        value={node.max_attempts ?? 1}
        min={1}
        max={10}
        onChange={(n) => onChange({ ...node, max_attempts: n ?? 1 })}
        disabled={readOnly}
        hint="After the last, the step takes its Failed connection."
      />
      <NumberField
        label="Minutes per attempt"
        optional
        min={1}
        value={node.timeout_minutes}
        onChange={(timeout_minutes) => onChange({ ...node, timeout_minutes })}
        disabled={readOnly}
        hint="Empty keeps the project's limit."
      />
      <NumberField
        label="Visits"
        optional
        min={1}
        value={node.max_visits}
        onChange={(max_visits) => onChange({ ...node, max_visits })}
        disabled={readOnly}
        hint="How often a loop may come back here."
      />
    </>
  )
}

function AgentFields(props: Props<AgentNode> & { agents: AgentOption[] }) {
  const { node, onChange, readOnly } = props
  return (
    <Tabs defaultValue="contract" className="flex flex-col gap-4">
      <TabsList aria-label="Agent step">
        <TabsTrigger value="contract">Contract</TabsTrigger>
        <TabsTrigger value="outputs">Outputs</TabsTrigger>
        <TabsTrigger value="execution">Execution</TabsTrigger>
      </TabsList>
      <TabsContent value="contract" className="flex flex-col gap-5">
        <ContractTab {...props} />
      </TabsContent>
      <TabsContent value="outputs" className="flex flex-col gap-3">
        <p className="text-body-sm text-muted-foreground">
          What the agent must report. The engine checks them and conditions read them.
        </p>
        <FieldList
          what="output"
          fields={node.outputs ?? []}
          onChange={(outputs) => onChange({ ...node, outputs })}
          disabled={readOnly}
        />
      </TabsContent>
      <TabsContent value="execution" className="flex flex-col gap-5">
        <ExecutionTab {...props} />
      </TabsContent>
    </Tabs>
  )
}

function HumanFields({ node, onChange, readOnly }: Props<HumanNode>) {
  return (
    <>
      <ChoiceField
        label="Asks for"
        value={node.request ?? 'approval'}
        onChange={(request) => onChange({ ...node, request })}
        disabled={readOnly}
        options={[
          { value: 'approval', label: 'Approval', description: 'Rejecting takes Failed' },
          { value: 'input', label: 'A form', description: 'The answers become outputs' },
        ]}
      />
      <TextField
        label="Prompt"
        multiline
        value={node.prompt ?? ''}
        onChange={(prompt) => onChange({ ...node, prompt })}
        disabled={readOnly}
        hint="Shown on the run page and posted on the issue."
      />
      <LinesField
        label="Shows"
        value={node.show}
        onChange={(show) => onChange({ ...node, show })}
        disabled={readOnly}
        hint="Earlier outputs the person reads before answering, one node.output path per line, such as prepare_upstream.pr_body."
      />
      {node.request === 'input' ? (
        <FieldList
          what="field"
          fields={node.fields ?? []}
          onChange={(fields) => onChange({ ...node, fields })}
          disabled={readOnly}
        />
      ) : null}
    </>
  )
}

function KindFields(props: Props & { agents: AgentOption[]; edges: WorkflowEdge[] }) {
  const { node, onChange, readOnly } = props
  switch (node.kind) {
    case 'agent':
      return <AgentFields {...props} node={node} onChange={onChange} />
    case 'human':
      return <HumanFields node={node} onChange={onChange} readOnly={readOnly} />
    case 'system':
      return (
        <>
          <ChoiceField
            label="Action"
            value={node.action}
            options={systemActions(node.action).map((value) => ({
              value,
              label: SYSTEM_LABEL[value],
            }))}
            onChange={(action) => onChange(withAction(node, action))}
            disabled={readOnly}
          />
          {node.action === 'implement' ? (
            <ImplementFields node={node} onChange={onChange} readOnly={readOnly} />
          ) : null}
          {node.action === 'review' ? (
            <Row
              label="Reviewer"
              id="node-reviewer"
              hint="Choose a profile to review in its role; create one on the role's page, under Agents. For several roles, add a review step for each before the post, or list them in the project's settings."
            >
              <AgentSelect
                id="node-reviewer"
                options={props.agents}
                value={node.agent ?? ''}
                onChange={(agent) => onChange({ ...node, agent })}
                label="Reviewer of the step"
                defaultLabel="The project's reviewers"
                disabled={readOnly}
              />
            </Row>
          ) : null}
          {node.action === 'report_build' ? (
            <LinesField
              label="Labels of the issue"
              value={node.labels}
              onChange={(labels) => onChange({ ...node, labels })}
              disabled={readOnly}
              hint="One per line; empty for none. With a label that the project's intake takes, a ticket of its own works on the issue. The bot needs the right to add labels."
            />
          ) : null}
          <NumberField
            label="Visits"
            optional
            min={1}
            value={node.max_visits}
            onChange={(max_visits) => onChange({ ...node, max_visits })}
            disabled={readOnly}
          />
        </>
      )
    case 'plugin':
      return <PluginFields node={node} onChange={onChange} readOnly={readOnly} />
    case 'join':
      return (
        <ChoiceField
          label="Waits for"
          value={node.policy ?? 'all'}
          onChange={(policy) => onChange({ ...node, policy })}
          disabled={readOnly}
          options={[
            { value: 'all', label: 'All branches' },
            { value: 'any', label: 'The first branch', description: 'Cancels the others' },
          ]}
        />
      )
    case 'terminal':
      return (
        <ChoiceField
          label="Ends the run as"
          value={node.result ?? 'success'}
          onChange={(result) => onChange({ ...node, result })}
          disabled={readOnly}
          options={[
            { value: 'success', label: 'Succeeded' },
            { value: 'failure', label: 'Failed' },
            { value: 'cancelled', label: 'Cancelled' },
          ]}
        />
      )
    default:
      return <Branches edges={props.edges.filter((e) => e.from === node.id)} kind={node.kind} />
  }
}

function Branches({ edges, kind }: { edges: WorkflowEdge[]; kind: string }) {
  return (
    <div className="flex flex-col gap-2">
      <p className="text-body-sm text-muted-foreground">
        {kind === 'condition'
          ? 'Takes the first branch whose condition holds; the one without a condition is the default. Choose a connection to edit its condition.'
          : 'Starts every branch at once. Their steps run one at a time.'}
      </p>
      <ul className="flex flex-col gap-1">
        {edges.map((e) => (
          <li key={e.id} className="rounded-md border border-border px-3 py-2 text-body-sm">
            <span className="font-mono">→ {e.to}</span>{' '}
            <span className="text-muted-foreground">
              {e.when || e.cel != null
                ? 'with a condition'
                : kind === 'condition'
                  ? 'default'
                  : EDGE_LABEL.completed}
            </span>
          </li>
        ))}
      </ul>
    </div>
  )
}

/** A node's properties, in a drawer over the canvas. */
export function NodeDrawer({
  node,
  start,
  issues,
  edges,
  agents,
  readOnly,
  onChange,
  onStart,
  onDelete,
  onClose,
}: {
  node: WorkflowNode
  start: boolean
  issues: string[]
  edges: WorkflowEdge[]
  agents: AgentOption[]
  readOnly: boolean
  onChange: (node: WorkflowNode) => void
  onStart: () => void
  onDelete: () => void
  onClose: () => void
}) {
  return (
    <Drawer
      open
      onClose={onClose}
      icon={KIND_ICON[node.kind]}
      kicker={KIND_LABEL[node.kind]}
      title={node.name || node.id}
      description={`${node.id}${start ? ' · starts here' : ''}`}
      footer={
        readOnly ? null : (
          <>
            <Button size="sm" variant="ghost" disabled={start} onClick={onStart}>
              <Flag />
              {start ? 'Starts here' : 'Start here'}
            </Button>
            <Button size="sm" variant="destructive" onClick={onDelete}>
              <Trash2 />
              Delete step
            </Button>
          </>
        )
      }
    >
      <Problems issues={issues} />
      <TextField
        label="Name"
        value={node.name}
        onChange={(name) => onChange({ ...node, name })}
        disabled={readOnly}
      />
      <TextField
        label="Description"
        multiline
        value={node.description ?? ''}
        onChange={(description) => onChange({ ...node, description })}
        disabled={readOnly}
      />
      <KindFields
        node={node}
        onChange={onChange}
        readOnly={readOnly}
        agents={agents}
        edges={edges}
      />
    </Drawer>
  )
}
