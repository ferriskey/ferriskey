import { createContext, useCallback, useContext, useMemo, useState, type ReactNode } from 'react'
import { defaultTheme, mergeWithDefaults, type PortalThemeConfig } from '@/lib/portal-theme/theme'
import {
  disableDarkPalette,
  enableDarkPalette,
  hasDarkPalette,
  paletteView,
  setPaletteColor,
  type Palette,
} from '@/lib/portal-theme/dark-palette'
import type { Schemas } from '@/api/api.client'

/**
 * Theme builder sidebar is now organised by component rather than by token
 * type — admins think "I want to customise my buttons", not "I want to edit
 * the colors palette then jump to borders then to fonts". Each tab pulls the
 * relevant subset of color / font / border / spacing tokens into one place.
 */
export type BuilderTab =
  | 'buttons'
  | 'inputs'
  | 'widget'
  | 'typography'
  | 'page'

type PortalThemeContextValue = {
  theme: PortalThemeConfig
  config: PortalThemeConfig
  savedTheme: PortalThemeConfig
  isDirty: boolean
  palette: Palette
  setPalette: (palette: Palette) => void
  darkPaletteEnabled: boolean
  setDarkPaletteEnabled: (enabled: boolean) => void
  activeTab: BuilderTab
  setActiveTab: (tab: BuilderTab) => void
  setColor: <K extends keyof PortalThemeConfig['colors']>(
    key: K,
    value: PortalThemeConfig['colors'][K],
  ) => void
  setFont: <K extends keyof PortalThemeConfig['fonts']>(
    key: K,
    value: PortalThemeConfig['fonts'][K],
  ) => void
  setBorder: <K extends keyof PortalThemeConfig['borders']>(
    key: K,
    value: PortalThemeConfig['borders'][K],
  ) => void
  setSpacing: <K extends keyof PortalThemeConfig['spacing']>(
    key: K,
    value: PortalThemeConfig['spacing'][K],
  ) => void
  discard: () => void
  markSaved: (saved: PortalThemeConfig) => void
}

const PortalThemeContext = createContext<PortalThemeContextValue | null>(null)

export function PortalThemeProvider({
  initial,
  children,
}: {
  initial: Schemas.PortalThemeConfig | undefined
  children: ReactNode
}) {
  const seed = useMemo(() => mergeWithDefaults(initial), [initial])
  const [config, setConfig] = useState<PortalThemeConfig>(seed)
  const [savedTheme, setSavedTheme] = useState<PortalThemeConfig>(seed)
  const [activeTab, setActiveTab] = useState<BuilderTab>('buttons')
  const [selectedPalette, setPalette] = useState<Palette>('light')

  const isDirty = useMemo(() => JSON.stringify(config) !== JSON.stringify(savedTheme), [config, savedTheme])

  const darkPaletteEnabled = hasDarkPalette(config)
  const palette: Palette = darkPaletteEnabled ? selectedPalette : 'light'
  const theme = useMemo(() => paletteView(config, palette), [config, palette])

  const setDarkPaletteEnabled = useCallback((enabled: boolean) => {
    setConfig((prev) => (enabled ? enableDarkPalette(prev) : disableDarkPalette(prev)))
    setPalette(enabled ? 'dark' : 'light')
  }, [])

  const setColor = useCallback<PortalThemeContextValue['setColor']>(
    (key, value) => {
      setConfig((prev) => setPaletteColor(prev, palette, key, value))
    },
    [palette],
  )

  const setFont = useCallback<PortalThemeContextValue['setFont']>((key, value) => {
    setConfig((prev) => ({ ...prev, fonts: { ...prev.fonts, [key]: value } }))
  }, [])

  const setBorder = useCallback<PortalThemeContextValue['setBorder']>((key, value) => {
    setConfig((prev) => ({ ...prev, borders: { ...prev.borders, [key]: value } }))
  }, [])

  const setSpacing = useCallback<PortalThemeContextValue['setSpacing']>((key, value) => {
    setConfig((prev) => ({ ...prev, spacing: { ...prev.spacing, [key]: value } }))
  }, [])

  const discard = useCallback(() => setConfig(savedTheme), [savedTheme])

  const markSaved = useCallback((saved: PortalThemeConfig) => {
    setSavedTheme(saved)
    setConfig(saved)
  }, [])

  const value: PortalThemeContextValue = {
    theme,
    config,
    savedTheme,
    isDirty,
    palette,
    setPalette,
    darkPaletteEnabled,
    setDarkPaletteEnabled,
    activeTab,
    setActiveTab,
    setColor,
    setFont,
    setBorder,
    setSpacing,
    discard,
    markSaved,
  }

  return <PortalThemeContext.Provider value={value}>{children}</PortalThemeContext.Provider>
}

export function usePortalThemeContext() {
  const ctx = useContext(PortalThemeContext)
  if (!ctx) throw new Error('usePortalThemeContext must be used inside PortalThemeProvider')
  return ctx
}

export { defaultTheme }
