export interface StyleTokens {
  page: {
    padding: string
    maxWidth: string
    sectionGap: string
    blockGap: string
  }

  header: {
    title: string
    spacing: string
  }

  table: {
    cellPadding: string
    headerPadding: string
    text: string
    headerText: string
    showFooterAggregates: boolean
    sortable: boolean
    selectable: boolean
  }

  card: {
    padding: string
    gap: string
    columns: string
    showFlows: boolean
  }

  surface: {
    panel: string
    divider: string
  }

  toolbar: {
    showViewToggle: boolean
  }
}

export const tokens: StyleTokens = {
  page: {
    padding: 'px-4 pt-6 pb-16 md:px-9 md:pt-8',
    maxWidth: 'max-w-[1120px]',
    sectionGap: 'space-y-4',
    blockGap: 'space-y-6',
  },
  header: {
    title: 'text-[26px] leading-[1.12] font-semibold tracking-[-0.04em] sm:text-[34px]',
    spacing: 'pb-6',
  },
  table: {
    cellPadding: 'py-2.5 pr-3.5 pl-0 first:pl-1',
    headerPadding: 'pt-2 pb-[9px] pr-3.5 pl-0 first:pl-1',
    text: 'text-sm',
    headerText:
      'text-[13px] font-medium text-neutral-500',
    showFooterAggregates: true,
    sortable: true,
    selectable: true,
  },
  card: {
    padding: 'p-3',
    gap: 'gap-2',
    columns: 'sm:grid-cols-2 lg:grid-cols-3 2xl:grid-cols-4',
    showFlows: true,
  },
  surface: {
    panel: 'rounded-xl border border-fk-line bg-fk-surface',
    divider: 'divide-y divide-fk-line-soft',
  },
  toolbar: {
    showViewToggle: true,
  },
}
