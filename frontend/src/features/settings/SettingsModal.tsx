// Settings (07-ui §6, checklist G1–G7): a section list with search, one
// section at a time. Fills the window when it is small.
import { useEffect, useMemo, useState } from 'react';
import { Search, Settings, X } from 'lucide-react';
import type { AppConfig, EditionInfo, EngineStatus, FamilyEffort, ModelProfile, ProviderInfo, ProviderPreset } from '../../api/types';
import { AgentSection } from './AgentSection';
import { HooksSection } from './HooksSection';
import { McpSection } from './McpSection';
import { SkillsSection } from './SkillsSection';
import { GeneralSection } from './GeneralSection';
import { ModelsSection } from './ModelsSection';
import { AboutSection, EngineSection, PermissionsSection, ProfileSection, SHORTCUTS, ShortcutsSection } from './OtherSections';
import { ProvidersPanel } from './ProvidersPanel';
import { DownloadsSection } from './DownloadsSection';
import { TerminalSection } from './TerminalSection';
import { useDownloads } from '../../state/downloads';

export type SettingsTab = 'general' | 'models' | 'providers' | 'profile' | 'skills' | 'engine' | 'agent' | 'permissions' | 'hooks' | 'mcp' | 'terminal' | 'downloads' | 'shortcuts' | 'about';

/** Section names plus words people search for (checklist G5). */
const SECTIONS: Array<{ id: SettingsTab; label: string; keywords: string }> = [
  { id: 'general', label: 'General', keywords: 'home folder sessions models folder llama default model auto title startup offline look animation greetings flavor' },
  { id: 'models', label: 'Models', keywords: 'gguf scan context experts cpu moe kv cache sampler temperature top p min p thinking vision mmproj effort max output' },
  { id: 'providers', label: 'Providers', keywords: 'cloud api key gemini openai openrouter groq fetch models offline' },
  { id: 'profile', label: 'Profile', keywords: 'instructions about me system prompt presets commands' },
  { id: 'skills', label: 'Skills', keywords: 'skills skill.md agent skills load_skill claude antigravity folder instructions' },
  { id: 'engine', label: 'Engine', keywords: 'llama-server vram gpu memory spill log last requests latency' },
  { id: 'agent', label: 'Agent', keywords: 'limits rounds tool rounds loop guard repeat nudges timeout background server watcher sub-agents output cleanup leaks no limit think history' },
  { id: 'permissions', label: 'Permissions', keywords: 'tools ask auto off python shell powershell files web agents delegate' },
  { id: 'hooks', label: 'Hooks', keywords: 'hooks rules before after tool block command format test check automatic guard' },
  { id: 'mcp', label: 'MCP servers', keywords: 'mcp model context protocol servers tools github blender connect npx uvx secrets json paste' },
  { id: 'terminal', label: 'Terminal', keywords: 'terminal shell console powershell bash cmd wsl git bash scrollback' },
  { id: 'downloads', label: 'Downloads', keywords: 'download hugging face engine llama.cpp build progress resume' },
  { id: 'shortcuts', label: 'Shortcuts', keywords: `keyboard keys ${SHORTCUTS.map(([k, w]) => `${k} ${w}`).join(' ')}` },
  { id: 'about', label: 'About', keywords: 'version edition home runtime keiki' },
];

interface SettingsModalProps {
  open: boolean;
  initialTab?: SettingsTab;
  config: AppConfig;
  models: ModelProfile[];
  familyEfforts?: FamilyEffort[];
  providers: ProviderInfo[];
  providerPresets: ProviderPreset[];
  activeSessionId: string | null;
  /** The open chat's linked folder, or ''. */
  linkedFolder: string;
  engine: EngineStatus;
  edition?: EditionInfo;
  apiVersion?: number;
  onProvidersChange: (p: ProviderInfo[]) => void;
  onClose: () => void;
  onConfigSaved: (cfg: AppConfig) => void;
  onModelsSaved: (models: ModelProfile[]) => void;
  onFlavorReload: () => void;
  onToast: (msg: string) => void;
}

export function SettingsModal(props: SettingsModalProps) {
  const { open, initialTab = 'general', config, models, onClose, onToast } = props;
  const [tab, setTab] = useState<SettingsTab>(initialTab);
  const [query, setQuery] = useState('');
  useEffect(() => {
    if (open) {
      setTab(initialTab);
      setQuery('');
    }
  }, [open, initialTab]);
  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => e.key === 'Escape' && onClose();
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, onClose]);

  const downloads = useDownloads();
  const visible = useMemo(() => {
    const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    // Downloads shows once there is something in it (07-ui §6).
    return SECTIONS.filter((s) => (s.id !== 'downloads' || downloads.length > 0 || tab === 'downloads') && words.every((w) => `${s.label} ${s.keywords}`.toLowerCase().includes(w)));
  }, [query, downloads.length, tab]);
  useEffect(() => {
    if (visible.length && !visible.some((s) => s.id === tab)) setTab(visible[0].id);
  }, [visible, tab]);

  if (!open) return null;

  return (
    <div
      onClick={(e) => e.target === e.currentTarget && onClose()}
      className="fixed inset-0 z-50 bg-black/70 backdrop-blur-sm flex items-center justify-center md:p-4"
    >
      <div className="w-full h-full md:w-[min(1100px,94vw)] md:h-[88vh] md:rounded-2xl bg-obsidian-surface border border-obsidian-border shadow-2xl overflow-hidden flex">
        <nav className="w-48 shrink-0 border-r border-obsidian-border flex flex-col">
          <div className="h-11 px-3 flex items-center gap-2 border-b border-obsidian-border">
            <Settings className="w-4 h-4 text-orchid-blue" />
            <span className="text-sm font-semibold text-obsidian-text">Settings</span>
          </div>
          <div className="p-2">
            <div className="flex items-center gap-1.5 h-7 px-2 rounded-md bg-obsidian-bg border border-obsidian-border focus-within:border-orchid-blue/60">
              <Search className="w-3 h-3 text-obsidian-muted" />
              <input
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder="Search settings"
                className="flex-1 min-w-0 bg-transparent text-xs text-obsidian-text focus:outline-none"
              />
            </div>
          </div>
          <div className="flex-1 overflow-y-auto px-2 space-y-0.5">
            {visible.map((s) => (
              <button
                key={s.id}
                type="button"
                onClick={() => setTab(s.id)}
                className={`w-full text-left px-2.5 py-1.5 rounded-md text-xs transition ${
                  tab === s.id ? 'bg-obsidian-elevated text-obsidian-text' : 'text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-elevated/50'
                }`}
              >
                {s.label}
              </button>
            ))}
            {visible.length === 0 && <div className="px-2.5 py-2 text-[11px] text-obsidian-muted">Nothing matches</div>}
          </div>
        </nav>
        <div className="flex-1 min-w-0 flex flex-col">
          <div className="h-11 px-4 flex items-center justify-between border-b border-obsidian-border shrink-0">
            <span className="text-xs text-obsidian-muted">{SECTIONS.find((s) => s.id === tab)?.label}</span>
            <button type="button" onClick={onClose} title="Close (Esc)" className="p-1 rounded-md text-obsidian-muted hover:text-obsidian-text hover:bg-obsidian-elevated">
              <X className="w-4 h-4" />
            </button>
          </div>
          <div className={`flex-1 min-h-0 p-5 ${tab === 'models' || tab === 'profile' ? 'flex flex-col' : 'overflow-y-auto'}`}>
            {tab === 'general' && (
              <GeneralSection config={config} models={models} edition={props.edition} onConfigSaved={props.onConfigSaved} onFlavorReload={props.onFlavorReload} onToast={onToast} />
            )}
            {tab === 'models' && (
              <ModelsSection
                config={config}
                models={models}
                familyEfforts={props.familyEfforts}
                providers={props.providers}
                providerPresets={props.providerPresets}
                loadedModelId={props.engine.model_id}
                onModelsSaved={props.onModelsSaved}
                onConfigSaved={props.onConfigSaved}
                onToast={onToast}
                onOpenDownloads={() => setTab('downloads')}
              />
            )}
            {tab === 'downloads' && <DownloadsSection onToast={onToast} />}
            {tab === 'providers' && (
              <ProvidersPanel
                config={config}
                providers={props.providers}
                presets={props.providerPresets}
                models={models}
                onConfigSaved={props.onConfigSaved}
                onProvidersChange={props.onProvidersChange}
                onModelsChange={props.onModelsSaved}
                onToast={onToast}
              />
            )}
            {tab === 'profile' && <ProfileSection config={config} onConfigSaved={props.onConfigSaved} onToast={onToast} />}
            {tab === 'skills' && <SkillsSection config={config} onConfigSaved={props.onConfigSaved} onToast={onToast} />}
            {tab === 'engine' && (
              <EngineSection engine={props.engine} sessionId={props.activeSessionId} config={config} onConfigSaved={props.onConfigSaved} onToast={onToast} />
            )}
            {tab === 'agent' && <AgentSection config={config} onConfigSaved={props.onConfigSaved} onToast={onToast} />}
            {tab === 'permissions' && <PermissionsSection config={config} onConfigSaved={props.onConfigSaved} onToast={onToast} />}
            {tab === 'hooks' && <HooksSection config={config} linkedFolder={props.linkedFolder} onToast={onToast} />}
            {tab === 'mcp' && <McpSection config={config} linkedFolder={props.linkedFolder} keiki={props.edition?.mode === 'keiki'} onToast={onToast} />}
            {tab === 'terminal' && <TerminalSection config={config} onConfigSaved={props.onConfigSaved} onToast={onToast} />}
            {tab === 'shortcuts' && <ShortcutsSection />}
            {tab === 'about' && <AboutSection edition={props.edition} apiVersion={props.apiVersion} />}
          </div>
        </div>
      </div>
    </div>
  );
}
