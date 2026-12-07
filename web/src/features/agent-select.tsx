import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import type { AgentOption } from '@/lib/api/types'
import { groupOptions, optionSummary } from '@/lib/agents'

/** Radix Select needs a non-empty value; this one stands for "none chosen". */
export const DEFAULT_AGENT = '__default'

/**
 * A select of the agents a project or ticket can choose: profiles (role ·
 * runtime · model · account), then runtimes with their default sign-in. The
 * value is the agent key, a runtime name or `profile:<id>`.
 */
export function AgentSelect({
  options,
  value,
  onChange,
  label,
  defaultLabel,
  disabled,
  className,
  id,
}: {
  options: AgentOption[]
  value: string
  onChange: (value: string) => void
  label: string
  defaultLabel?: string
  disabled?: boolean
  className?: string
  id?: string
}) {
  const { profiles, runtimes } = groupOptions(options)
  const known = options.some((o) => o.key === value)
  return (
    <Select
      value={value || DEFAULT_AGENT}
      onValueChange={(v) => onChange(v === DEFAULT_AGENT ? '' : v)}
      disabled={disabled}
    >
      <SelectTrigger aria-label={label} className={className} id={id}>
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {defaultLabel ? <SelectItem value={DEFAULT_AGENT}>{defaultLabel}</SelectItem> : null}
        {value && !known ? <SelectItem value={value}>{value}</SelectItem> : null}
        {profiles.length ? (
          <SelectGroup>
            <SelectLabel>Profiles</SelectLabel>
            {profiles.map((o) => (
              <SelectItem key={o.key} value={o.key} description={optionSummary(o)}>
                {o.label}
              </SelectItem>
            ))}
          </SelectGroup>
        ) : null}
        <SelectGroup>
          {profiles.length ? <SelectLabel>Runtimes</SelectLabel> : null}
          {runtimes.map((o) => (
            <SelectItem
              key={o.key}
              value={o.key}
              description={profiles.length ? optionSummary(o) : undefined}
            >
              {o.label}
            </SelectItem>
          ))}
        </SelectGroup>
      </SelectContent>
    </Select>
  )
}
