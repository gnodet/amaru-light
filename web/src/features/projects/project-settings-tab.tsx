import { Settings2 } from 'lucide-react'
import { ProjectSettingsSections } from './project-card'
import { useProject } from './project-context'
import { Section } from './section'

/** Every setting of the project file, defaults included. */
export function ProjectSettingsTab() {
  const { project, info } = useProject()
  return (
    <Section
      icon={Settings2}
      title="Project file"
      description="Every setting, defaults included, with its key. Edit the file and restart the daemon to change them."
    >
      <ProjectSettingsSections project={project} options={info.agent_options} />
    </Section>
  )
}
