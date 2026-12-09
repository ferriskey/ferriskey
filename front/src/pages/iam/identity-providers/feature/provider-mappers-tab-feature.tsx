import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import type { Schemas } from '@/api/api.client'
import {
  useCreateIdentityProviderMapper,
  useDeleteIdentityProviderMapper,
  useIdentityProviderMapperTypes,
  useIdentityProviderMappers,
  useUpdateIdentityProviderMapper,
} from '@/api/identity-provider-mappers.api'
import { useGroup } from '@/api/group.api'
import { useGetRole } from '@/api/role.api'
import { apiErrorMessage } from '@/lib/api-error'
import MapperFormDialog from '../ui/mapper-form-dialog'
import ProviderMappersTab from '../ui/provider-mappers-tab'
import { roleOptionLabel } from '../mappers/mapper-relation-sources'
import {
  buildMapperBody,
  draftFromMapper,
  emptyDraft,
  targetSummary,
  validateMapperDraft,
  type MapperDraft,
} from '../mappers/mapper-form'

type Mapper = Schemas.IdentityProviderMapperResponse

type DialogState = { mode: 'create' } | { mode: 'edit'; id: string } | null

interface ProviderMappersTabFeatureProps {
  realm: string
  alias: string
}

const configField = (config: unknown, key: string): string => {
  if (typeof config !== 'object' || config === null) return ''
  const value = (config as Record<string, unknown>)[key]
  return typeof value === 'string' ? value : ''
}

function MapperTarget({ realm, mapper }: { realm: string; mapper: Mapper }) {
  const roleId = configField(mapper.config, 'role_id')
  const groupId = configField(mapper.config, 'group_id')
  const organizationId = configField(mapper.config, 'organization_id')
  const { data: role } = useGetRole({ realm, roleId: roleId || undefined })
  const { data: group } = useGroup({
    realm,
    orgId: organizationId || undefined,
    groupId: groupId || undefined,
  })

  return (
    <>
      {targetSummary(mapper.type, mapper.config, {
        role: () => (role?.data ? roleOptionLabel(role.data) : undefined),
        group: () => group?.name,
      })}
    </>
  )
}

export default function ProviderMappersTabFeature({ realm, alias }: ProviderMappersTabFeatureProps) {
  const { t } = useTranslation('identity-provider')
  const {
    data,
    isLoading,
    isError: listFailed,
    refetch: refetchList,
  } = useIdentityProviderMappers({ realm, alias })
  const {
    data: catalog,
    isError: catalogFailed,
    refetch: refetchCatalog,
  } = useIdentityProviderMapperTypes({ realm })
  const { mutate: createMapper, isPending: creating } = useCreateIdentityProviderMapper()
  const { mutate: updateMapper, isPending: updating } = useUpdateIdentityProviderMapper()
  const { mutate: deleteMapper } = useDeleteIdentityProviderMapper()

  const [dialog, setDialog] = useState<DialogState>(null)
  const [draft, setDraft] = useState<MapperDraft>(emptyDraft)
  const [attempted, setAttempted] = useState(false)
  const [submitError, setSubmitError] = useState<string | undefined>()

  const dialogRef = useRef<DialogState>(null)
  useEffect(() => {
    dialogRef.current = dialog
  }, [dialog])

  const handleRetry = () => {
    if (listFailed) void refetchList()
    if (catalogFailed) void refetchCatalog()
  }

  const descriptor = catalog?.types.find((entry) => entry.type === draft.type)
  const validation = validateMapperDraft(draft, descriptor)
  const errors = attempted ? validation : {}

  const typeName = (type: string) =>
    t(`mappers.types.${type}`, {
      defaultValue: catalog?.types.find((entry) => entry.type === type)?.display_name ?? type,
    })

  const openCreate = () => {
    setDraft(emptyDraft())
    setAttempted(false)
    setSubmitError(undefined)
    setDialog({ mode: 'create' })
  }

  const openEdit = (mapper: Mapper) => {
    setDraft(draftFromMapper(mapper))
    setAttempted(false)
    setSubmitError(undefined)
    setDialog({ mode: 'edit', id: mapper.id })
  }

  const handleSubmit = () => {
    setAttempted(true)
    setSubmitError(undefined)
    if (!descriptor || Object.keys(validation).length > 0 || !dialog) return

    const submitted = dialog
    const body = buildMapperBody(draft, descriptor)
    const onSuccess = (message: string) => () => {
      setDialog((current) => (current === submitted ? null : current))
      toast.success(message)
    }
    const onError = (fallback: string) => (error: unknown) => {
      const message = apiErrorMessage(error, fallback)
      if (dialogRef.current === submitted) setSubmitError(message)
      toast.error(message)
    }

    if (dialog.mode === 'create') {
      createMapper(
        { path: { realm_name: realm, alias }, body },
        { onSuccess: onSuccess(t('mappers.toast.create_success')), onError: onError(t('mappers.toast.create_error')) }
      )
      return
    }

    updateMapper(
      { path: { realm_name: realm, alias, mapper_id: dialog.id }, body },
      { onSuccess: onSuccess(t('mappers.toast.update_success')), onError: onError(t('mappers.toast.update_error')) }
    )
  }

  const handleDelete = (mapper: Mapper) =>
    deleteMapper(
      { path: { realm_name: realm, alias, mapper_id: mapper.id } },
      {
        onSuccess: () => toast.success(t('mappers.toast.delete_success')),
        onError: (error) => toast.error(apiErrorMessage(error, t('mappers.toast.delete_error'))),
      }
    )

  return (
    <>
      <ProviderMappersTab
        mappers={data?.data ?? []}
        isLoading={isLoading}
        isError={listFailed || catalogFailed}
        onRetry={handleRetry}
        typeName={typeName}
        renderTarget={(mapper) => <MapperTarget realm={realm} mapper={mapper} />}
        onCreate={openCreate}
        onEdit={openEdit}
        onDelete={handleDelete}
      />

      <MapperFormDialog
        open={dialog !== null}
        mode={dialog?.mode ?? 'create'}
        realm={realm}
        catalog={catalog}
        draft={draft}
        errors={errors}
        pending={creating || updating}
        submitError={submitError}
        onDraftChange={(next) => {
          if (creating || updating) return
          setSubmitError(undefined)
          setDraft(next)
        }}
        onOpenChange={(open) => !open && setDialog(null)}
        onSubmit={handleSubmit}
      />
    </>
  )
}
