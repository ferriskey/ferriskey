import { useMemo } from 'react'
import { useTranslation } from 'react-i18next'
import { Segmented, type SegmentedItem } from '@/components/kit'
import { Switch } from '@/components/ui/switch'
import type { Palette } from '@/lib/portal-theme/dark-palette'
import { usePortalThemeContext } from '../../context/portal-theme-context'
import { ControlRow } from '../controls/control-row'
import { PanelHeader } from './section'

const LIGHT: Palette = 'light'
const DARK: Palette = 'dark'

export function PalettePanel() {
  const { t } = useTranslation('portal')
  const { palette, setPalette, darkPaletteEnabled, setDarkPaletteEnabled } = usePortalThemeContext()

  const items = useMemo<SegmentedItem[]>(
    () => [
      { key: LIGHT, label: t('builder.panel.palette.light') },
      { key: DARK, label: t('builder.panel.palette.dark') },
    ],
    [t],
  )
  const enabledLabel = t('builder.panel.palette.dark_enabled')

  return (
    <div className='flex flex-col border-b border-border pb-3'>
      <PanelHeader
        title={t('builder.panel.palette.title')}
        description={t('builder.panel.palette.description')}
      />
      <div className='flex flex-col gap-1.5'>
        <ControlRow label={enabledLabel}>
          <Switch
            checked={darkPaletteEnabled}
            onCheckedChange={setDarkPaletteEnabled}
            aria-label={enabledLabel}
          />
        </ControlRow>
        {darkPaletteEnabled && (
          <ControlRow label={t('builder.panel.palette.editing')}>
            <Segmented
              items={items}
              value={palette}
              onChange={(key) => setPalette(key === DARK ? DARK : LIGHT)}
            />
          </ControlRow>
        )}
      </div>
    </div>
  )
}
