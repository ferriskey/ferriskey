import { useMemo } from 'react'
import { useNavigate, useParams } from 'react-router-dom'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import {
  useActivatePortalTheme,
  useCreatePortalTheme,
  useDeactivatePortalTheme,
  useDeletePortalTheme,
  useGetActivePortalTheme,
  useGetPortalPageRequirements,
  useImportPortalTheme,
  useListPortalThemes,
  usePortalThemeCount,
  useUpdatePortalThemePage,
  PORTAL_THEME_FILTER_KEYS,
  type PortalThemesQuery,
} from '@/api/portal-theme.api'
import { usePagedListing } from '@/components/kit'
import { usePortalLayoutsByIds } from '@/api/portal-layouts.api'
import { downloadPortalThemeExport, readExportFile } from '@/api/builder-export'
import { DEFAULT_PAGE_TYPES, defaultPageTree } from '@/lib/builder-portal'
import { defaultTheme } from '@/lib/portal-theme/theme'
import type { RouterParams } from '@/routes/router'
import { usePortalUrls } from '../use-portal-urls'
import { failingPages, requirementsByPage, statusesForTheme } from '../theme-validation'
import PagePortalThemes, { type PortalThemeRow } from '../ui/page-portal-themes'

export default function PagePortalThemesFeature() {
  const { t } = useTranslation('portal')
  const portal = usePortalUrls()
  const { realm_name } = useParams<RouterParams>()
  const navigate = useNavigate()
  const realm = realm_name ?? 'master'

  const listing = usePagedListing(PORTAL_THEME_FILTER_KEYS)
  const { data: listData, isLoading } = useListPortalThemes({
    realm,
    query: listing.apiQuery as PortalThemesQuery,
    keepPrevious: true,
  })
  const total = usePortalThemeCount({ realm })
  const activatable = usePortalThemeCount({ realm, filter: { activatable: true } })
  const { data: activeData } = useGetActivePortalTheme({ realm, pageType: 'login' })
  const layoutIds = useMemo(
    () =>
      (listData?.data ?? []).flatMap((theme) => (theme.layout_id ? [theme.layout_id] : [])),
    [listData]
  )
  const { layouts } = usePortalLayoutsByIds({ realm, ids: layoutIds })
  const { data: requirementsData } = useGetPortalPageRequirements({ realm })

  const { mutate: createTheme, isPending: isCreating } = useCreatePortalTheme()
  const { mutateAsync: updatePage } = useUpdatePortalThemePage()
  const { mutate: importTheme } = useImportPortalTheme()
  const { mutate: deleteTheme } = useDeletePortalTheme()
  const { mutate: activateTheme } = useActivatePortalTheme()
  const { mutate: deactivateTheme, isPending: isDeactivating } = useDeactivatePortalTheme()

  const activeThemeId = activeData?.theme_id ?? null

  const rows = useMemo<PortalThemeRow[]>(() => {
    const requirements = requirementsByPage(requirementsData?.data)
    const layoutNames = new Map(layouts.map((layout) => [layout.id, layout.name]))
    return (listData?.data ?? []).map((theme) => ({
      theme,
      isActive: activeThemeId === theme.id,
      layoutName: theme.layout_id ? layoutNames.get(theme.layout_id) : undefined,
      failures: failingPages(statusesForTheme(theme, requirements)),
    }))
  }, [listData, layouts, requirementsData, activeThemeId])

  const seedDefaultPages = async (themeId: string) => {
    let failed = 0
    for (const pageType of DEFAULT_PAGE_TYPES) {
      try {
        await updatePage({
          path: { realm_name: realm, theme_id: themeId, page_type: pageType },
          body: { tree: defaultPageTree(pageType) },
        })
      } catch {
        failed += 1
      }
    }

    if (failed > 0) {
      toast.warning(t('themes.toast.seed_failed', { count: failed }))
    }
  }

  const handleCreate = (name: string) => {
    createTheme(
      {
        path: { realm_name: realm },
        body: { name, config: defaultTheme },
      },
      {
        onSuccess: async (res) => {
          const newId = res?.data?.id
          if (!newId) return
          await seedDefaultPages(newId)
          navigate(`${portal.theme(newId)}/theme`)
        },
      }
    )
  }

  const handleImport = (file: File) => {
    readExportFile(file)
      .then((envelope) => {
        importTheme({ path: { realm_name: realm }, body: envelope as never })
      })
      .catch((error: Error) => toast.error(error.message))
  }

  return (
    <PagePortalThemes
      rows={rows}
      listing={listing}
      pagination={listData?.metadata}
      counts={{
        total: total.count,
        active: activeThemeId ? 1 : 0,
        activatable: activatable.count,
      }}
      isLoading={isLoading}
      isCreating={isCreating}
      isDeactivating={isDeactivating}
      themeHref={(themeId) => `${portal.theme(themeId)}/theme`}
      onCreate={handleCreate}
      onActivate={(themeId) =>
        activateTheme({ path: { realm_name: realm, theme_id: themeId } })
      }
      onDeactivate={() => deactivateTheme({ path: { realm_name: realm } })}
      onDelete={(themeId) => deleteTheme({ path: { realm_name: realm, theme_id: themeId } })}
      onExport={(themeId) =>
        downloadPortalThemeExport(realm, themeId).catch(() =>
          toast.error(t('themes.toast.export_failed'))
        )
      }
      onImport={handleImport}
    />
  )
}
