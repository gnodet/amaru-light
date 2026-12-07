import {
  Background,
  BackgroundVariant,
  Controls,
  MarkerType,
  ReactFlow,
  type OnConnect,
  type OnEdgesChange,
  type OnNodesChange,
} from '@xyflow/react'
import '@xyflow/react/style.css'
import './canvas.css'
import type { ReactNode } from 'react'
import type { FlowEdge, StepNode } from '@/lib/workflows'
import { nodeTypes } from './step-node'

/** How an edge looks: its outcome, problems and, in a run, whether it was taken. */
export function styleEdges(edges: FlowEdge[], selected: string | null): FlowEdge[] {
  return edges.map((e) => {
    const on = e.data?.edge.on ?? 'completed'
    const bad = (e.data?.issues.length ?? 0) > 0
    const color = bad
      ? 'var(--destructive)'
      : e.data?.taken
        ? 'var(--success)'
        : on === 'failed' || on === 'blocked'
          ? 'var(--warning)'
          : on === 'handover'
            ? 'var(--info)'
            : undefined
    return {
      ...e,
      selected: e.id === selected,
      markerEnd: { type: MarkerType.ArrowClosed, color: color ?? 'var(--muted-foreground)' },
      style: {
        stroke: color,
        strokeWidth: e.id === selected ? 2.5 : e.data?.taken ? 2 : undefined,
        strokeDasharray: on === 'completed' ? undefined : '6 4',
      },
    }
  })
}

/** The graph on a pannable canvas; editing is on when the handlers are given. */
export function WorkflowCanvas({
  nodes,
  edges,
  onNodesChange,
  onEdgesChange,
  onConnect,
  onNodeClick,
  onEdgeClick,
  onPaneClick,
  editable,
  label,
  children,
}: {
  nodes: StepNode[]
  edges: FlowEdge[]
  onNodesChange?: OnNodesChange<StepNode>
  onEdgesChange?: OnEdgesChange<FlowEdge>
  onConnect?: OnConnect
  onNodeClick: (id: string) => void
  onEdgeClick?: (id: string) => void
  onPaneClick: () => void
  editable: boolean
  label: string
  children?: ReactNode
}) {
  return (
    <ReactFlow<StepNode, FlowEdge>
      className="workflow-canvas"
      aria-label={label}
      nodes={nodes}
      edges={edges}
      nodeTypes={nodeTypes}
      onNodesChange={onNodesChange}
      onEdgesChange={onEdgesChange}
      onConnect={onConnect}
      onNodeClick={(_, n) => onNodeClick(n.id)}
      onEdgeClick={(_, e) => onEdgeClick?.(e.id)}
      onPaneClick={onPaneClick}
      nodesDraggable={editable}
      nodesConnectable={editable}
      edgesFocusable
      deleteKeyCode={editable ? ['Backspace', 'Delete'] : null}
      fitView
      fitViewOptions={{ padding: 0.2, maxZoom: 1 }}
      minZoom={0.2}
    >
      <Background variant={BackgroundVariant.Dots} gap={20} size={1.5} />
      <Controls showInteractive={false} />
      {children}
    </ReactFlow>
  )
}
