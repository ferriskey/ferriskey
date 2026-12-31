import { useTranslation } from 'react-i18next'
import { Outlet, useLocation, useParams } from 'react-router-dom'
import type { RouterParams } from '@/routes/router'
import { CONSOLE_URL } from '@/routes/router'
import { Crumbs } from '../iam/crumbs'
import { ShellFrame } from '../shell-frame'
import {
  consoleItemKey,
  consoleSectionKey,
  consoleSections,
  findActiveSection,
  isSubItemActive,
  sectionUrl,
  subItemUrl,
} from './nav-config'

export function ConsoleShell() {
  const { t } = useTranslation()
  const { realm_name = 'master' } = useParams<RouterParams>()
  const { pathname } = useLocation()

  const section = findActiveSection(pathname, realm_name)
  const item = section?.subItems.find((entry) => isSubItemActive(pathname, realm_name, entry))

  const crumbs = section
    ? [
        { label: t(consoleSectionKey(section.key)), to: sectionUrl(realm_name, section) },
        ...(item && section.subItems.length > 1
          ? [{ label: t(consoleItemKey(item.key, 'label')) }]
          : []),
      ]
    : []

  const groups = consoleSections.map((entry) => ({
    key: entry.key,
    label: t(consoleSectionKey(entry.key)),
    items: entry.subItems.map((subItem) => ({
      key: subItem.key,
      to: subItemUrl(realm_name, subItem),
      label: t(consoleItemKey(subItem.key, 'label')),
      icon: subItem.icon,
      active: isSubItemActive(pathname, realm_name, subItem),
    })),
  }))

  return (
    <ShellFrame
      realm={realm_name}
      homeHref={`${CONSOLE_URL(realm_name)}/activity/live`}
      realmHrefFor={(name) => `${CONSOLE_URL(name)}/activity/live`}
      groups={groups}
      crumbs={<Crumbs crumbs={crumbs} />}
    >
      <Outlet />
    </ShellFrame>
  )
}
