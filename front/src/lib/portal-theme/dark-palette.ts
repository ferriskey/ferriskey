import type { Schemas } from '@/api/api.client'
import {
  mergeWithDefaults,
  withDarkPalette,
  type PortalThemeConfig,
  type ThemeColors,
} from './theme.ts'

export type Palette = 'light' | 'dark'

type WithDarkPalette = PortalThemeConfig & { darkColors: Schemas.ThemeColors }

export function hasDarkPalette(theme: PortalThemeConfig): theme is WithDarkPalette {
  return 'darkColors' in theme
}

export function paletteView(theme: PortalThemeConfig, palette: Palette): PortalThemeConfig {
  if (palette === 'light' || !hasDarkPalette(theme)) return theme
  return mergeWithDefaults(withDarkPalette(theme))
}

export function setPaletteColor<K extends keyof ThemeColors>(
  theme: PortalThemeConfig,
  palette: Palette,
  key: K,
  value: ThemeColors[K],
): PortalThemeConfig {
  if (palette === 'dark' && hasDarkPalette(theme)) {
    return { ...theme, darkColors: { ...theme.darkColors, [key]: value } }
  }
  return { ...theme, colors: { ...theme.colors, [key]: value } }
}

export function enableDarkPalette(theme: PortalThemeConfig): PortalThemeConfig {
  if (hasDarkPalette(theme)) return theme
  return { ...theme, darkColors: { ...theme.colors } }
}

export function disableDarkPalette(theme: PortalThemeConfig): PortalThemeConfig {
  if (!hasDarkPalette(theme)) return theme
  return {
    colors: theme.colors,
    fonts: theme.fonts,
    borders: theme.borders,
    spacing: theme.spacing,
  }
}
