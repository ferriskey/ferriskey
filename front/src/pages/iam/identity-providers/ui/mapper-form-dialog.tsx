import { useMemo } from 'react'
import { useTranslation } from 'react-i18next'
import { AlertTriangle, Plus, Trash2 } from 'lucide-react'
import { Button } from '@/components/kit/button'
import { ChoiceCards, RelationSelect } from '@/components/kit'
import type { Choice } from '@/components/kit'
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { cn } from '@/lib/utils'
import {
  addCondition,
  removeCondition,
  switchType,
  updateCondition,
  type MapperDraft,
  type MapperDraftErrors,
  type MapperFieldDescriptor,
  type MapperSyncMode,
  type MapperTypeDescriptor,
} from '../mappers/mapper-form'
import {
  groupSource,
  organizationSource,
  roleSource,
} from '../mappers/mapper-relation-sources'

export interface MapperCatalog {
  types: MapperTypeDescriptor[]
  match_kinds: string[]
  sync_modes: string[]
  properties: string[]
}

export interface MapperFormDialogProps {
  open: boolean
  mode: 'create' | 'edit'
  realm: string
  catalog: MapperCatalog | undefined
  draft: MapperDraft
  errors: MapperDraftErrors
  pending: boolean
  submitError?: string
  onDraftChange: (draft: MapperDraft) => void
  onOpenChange: (open: boolean) => void
  onSubmit: () => void
}

const SYNC_MODES: MapperSyncMode[] = ['import', 'force']

function FieldError({ message }: { message?: string }) {
  const { t } = useTranslation('identity-provider')
  if (!message) return null
  return <p className='mt-1.5 text-xs text-fk-danger'>{t(message)}</p>
}

function FormField({
  label,
  description,
  htmlFor,
  error,
  children,
}: {
  label: string
  description?: string
  htmlFor?: string
  error?: string
  children: React.ReactNode
}) {
  return (
    <div className='space-y-1.5'>
      <label
        htmlFor={htmlFor}
        className='block text-sm font-medium text-neutral-900 dark:text-neutral-100'
      >
        {label}
      </label>
      {description && (
        <p className='text-xs text-neutral-500 dark:text-neutral-400'>{description}</p>
      )}
      <div>{children}</div>
      <FieldError message={error} />
    </div>
  )
}

export default function MapperFormDialog({
  open,
  mode,
  realm,
  catalog,
  draft,
  errors,
  pending,
  submitError,
  onDraftChange,
  onOpenChange,
  onSubmit,
}: MapperFormDialogProps) {
  const { t } = useTranslation('identity-provider')
  const descriptor = catalog?.types.find((candidate) => candidate.type === draft.type)

  const roles = useMemo(() => roleSource(realm), [realm])
  const organizations = useMemo(() => organizationSource(realm), [realm])
  const organizationId = draft.values.organization_id ?? ''
  const groups = useMemo(() => groupSource(realm, organizationId), [realm, organizationId])

  const syncChoices: Choice<MapperSyncMode>[] = SYNC_MODES.map((value) => ({
    value,
    label: t(`mappers.sync.${value}.label`),
    description: t(`mappers.sync.${value}.description`),
  }))

  const setValue = (name: string, value: string) =>
    onDraftChange({ ...draft, values: { ...draft.values, [name]: value } })

  const renderField = (field: MapperFieldDescriptor) => {
    const value = draft.values[field.name] ?? ''
    const error = errors[field.name]
    const id = `mapper-${field.name}`

    switch (field.kind) {
      case 'claim_path':
        return (
          <FormField
            key={field.name}
            label={t('mappers.form.claim.label')}
            description={t('mappers.form.claim.hint')}
            htmlFor={id}
            error={error}
          >
            <Input
              id={id}
              value={value}
              onChange={(e) => setValue(field.name, e.target.value)}
              placeholder={t('mappers.form.claim.placeholder')}
              className='font-mono-ui'
              aria-invalid={Boolean(error)}
            />
          </FormField>
        )
      case 'string':
        return (
          <FormField
            key={field.name}
            label={t('mappers.form.attribute.label')}
            description={t('mappers.form.attribute.description')}
            htmlFor={id}
            error={error}
          >
            <Input
              id={id}
              value={value}
              onChange={(e) => setValue(field.name, e.target.value)}
              placeholder={t('mappers.form.attribute.placeholder')}
              aria-invalid={Boolean(error)}
            />
          </FormField>
        )
      case 'conditions':
        return (
          <FormField
            key={field.name}
            label={t('mappers.form.conditions.label')}
            description={t('mappers.form.conditions.description')}
            error={error}
          >
            <div className='space-y-2'>
              {draft.conditions.map((condition, index) => (
                <div
                  key={index}
                  className='grid grid-cols-[minmax(0,1fr)_7.5rem_minmax(0,1fr)_auto] items-center gap-2'
                >
                  <Input
                    aria-label={t('mappers.form.conditions.claim')}
                    placeholder={t('mappers.form.conditions.claim')}
                    value={condition.claim}
                    onChange={(e) =>
                      onDraftChange(updateCondition(draft, index, { claim: e.target.value }))
                    }
                    className='font-mono-ui'
                  />
                  <Select
                    value={condition.match}
                    onValueChange={(match) =>
                      onDraftChange(updateCondition(draft, index, { match }))
                    }
                  >
                    <SelectTrigger
                      className='w-full'
                      aria-label={t('mappers.form.conditions.match')}
                    >
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      {(catalog?.match_kinds ?? []).map((kind) => (
                        <SelectItem key={kind} value={kind}>
                          {t(`mappers.match.${kind}`, { defaultValue: kind })}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                  <Input
                    aria-label={t('mappers.form.conditions.value')}
                    placeholder={t('mappers.form.conditions.value')}
                    value={condition.value}
                    onChange={(e) =>
                      onDraftChange(updateCondition(draft, index, { value: e.target.value }))
                    }
                  />
                  <Button
                    type='button'
                    variant='ghost'
                    size='icon'
                    aria-label={t('mappers.form.conditions.remove')}
                    disabled={draft.conditions.length <= 1}
                    onClick={() => onDraftChange(removeCondition(draft, index))}
                    className='size-8 text-neutral-400 hover:text-fk-danger dark:text-neutral-500'
                  >
                    <Trash2 />
                  </Button>
                </div>
              ))}
              <Button
                type='button'
                variant='outline'
                size='sm'
                onClick={() => onDraftChange(addCondition(draft))}
              >
                <Plus /> {t('mappers.form.conditions.add')}
              </Button>
              {draft.conditions.some((condition) => condition.match === 'regex') && (
                <p className='text-xs text-neutral-500 dark:text-neutral-400'>
                  {t('mappers.form.conditions.regex_hint')}
                </p>
              )}
            </div>
          </FormField>
        )
      case 'role_id':
        return (
          <FormField
            key={field.name}
            label={t('mappers.form.role.label')}
            description={t('mappers.form.role.description')}
            error={error}
          >
            <RelationSelect
              source={roles}
              value={value || undefined}
              onChange={(id) => setValue(field.name, id ?? '')}
              label={t('mappers.form.role.label')}
              noneLabel={t('mappers.form.role.placeholder')}
            />
          </FormField>
        )
      case 'organization_id':
        return (
          <FormField
            key={field.name}
            label={t('mappers.form.organization.label')}
            description={t('mappers.form.organization.description')}
            error={error}
          >
            <RelationSelect
              source={organizations}
              value={value || undefined}
              onChange={(id) =>
                onDraftChange({
                  ...draft,
                  values: { ...draft.values, [field.name]: id ?? '', group_id: '' },
                })
              }
              label={t('mappers.form.organization.label')}
              noneLabel={t('mappers.form.organization.placeholder')}
            />
          </FormField>
        )
      case 'group_id':
        return (
          <FormField
            key={field.name}
            label={t('mappers.form.group.label')}
            description={
              organizationId
                ? t('mappers.form.group.description')
                : t('mappers.form.group.pick_organization')
            }
            error={error}
          >
            {organizationId ? (
              <RelationSelect
                key={organizationId}
                source={groups}
                value={value || undefined}
                onChange={(id) => setValue(field.name, id ?? '')}
                label={t('mappers.form.group.label')}
                noneLabel={t('mappers.form.group.placeholder')}
              />
            ) : null}
          </FormField>
        )
      case 'property':
        return (
          <FormField
            key={field.name}
            label={t('mappers.form.property.label')}
            description={t('mappers.form.property.description')}
            htmlFor={id}
            error={error}
          >
            <Select value={value} onValueChange={(next) => setValue(field.name, next)}>
              <SelectTrigger id={id} className='w-full max-w-xs'>
                <SelectValue placeholder={t('mappers.form.property.placeholder')} />
              </SelectTrigger>
              <SelectContent>
                {(catalog?.properties ?? []).map((property) => (
                  <SelectItem key={property} value={property}>
                    {t(`mappers.properties.${property}`, { defaultValue: property })}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </FormField>
        )
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className='flex max-h-[90vh] flex-col sm:max-w-2xl'>
        <DialogHeader>
          <DialogTitle>
            {mode === 'create' ? t('mappers.form.create_title') : t('mappers.form.edit_title')}
          </DialogTitle>
          <DialogDescription>{t('mappers.form.description')}</DialogDescription>
        </DialogHeader>

        <DialogBody className='scrollbar-hide flex flex-col gap-5 overflow-y-auto px-1 pb-1'>
          <fieldset disabled={pending} className='contents'>
            <FormField
              label={t('mappers.form.name.label')}
              description={t('mappers.form.name.description')}
              htmlFor='mapper-name'
              error={errors.name}
            >
              <Input
                id='mapper-name'
                value={draft.name}
                onChange={(e) => onDraftChange({ ...draft, name: e.target.value })}
                placeholder={t('mappers.form.name.placeholder')}
                aria-invalid={Boolean(errors.name)}
              />
            </FormField>

            <FormField
              label={t('mappers.form.type.label')}
              description={t('mappers.form.type.description')}
              htmlFor='mapper-type'
              error={errors.type}
            >
              <Select
                value={draft.type}
                onValueChange={(type) => onDraftChange(switchType(draft, type))}
              >
                <SelectTrigger id='mapper-type' className='w-full max-w-sm'>
                  <SelectValue placeholder={t('mappers.form.type.placeholder')} />
                </SelectTrigger>
                <SelectContent>
                  {(catalog?.types ?? []).map((entry) => (
                    <SelectItem key={entry.type} value={entry.type}>
                      {t(`mappers.types.${entry.type}`, { defaultValue: entry.display_name })}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </FormField>

            <FormField label={t('mappers.form.sync.label')}>
              <ChoiceCards
                label={t('mappers.form.sync.label')}
                value={draft.syncMode}
                onChange={(syncMode) => onDraftChange({ ...draft, syncMode })}
                options={syncChoices}
              />
              {draft.syncMode === 'force' && (
                <div
                  role='note'
                  className={cn(
                    'mt-3 flex gap-2.5 rounded-sm border px-3 py-2.5 text-[13px]',
                    'border-fk-amber-border bg-fk-amber-soft/50 text-neutral-700 dark:text-neutral-300'
                  )}
                >
                  <AlertTriangle className='mt-0.5 size-4 shrink-0 text-fk-amber' />
                  <div className='space-y-1'>
                    <p className='font-medium'>{t('mappers.force_warning.title')}</p>
                    <p>{t('mappers.force_warning.removal')}</p>
                    <p>{t('mappers.force_warning.manual_grant')}</p>
                    <p>{t('mappers.force_warning.preexisting')}</p>
                  </div>
                </div>
              )}
            </FormField>

            {descriptor?.fields.map(renderField)}

            {submitError && (
              <p role='alert' className='text-sm text-fk-danger'>
                {submitError}
              </p>
            )}
          </fieldset>
        </DialogBody>

        <DialogFooter>
          <Button type='button' variant='ghost' onClick={() => onOpenChange(false)}>
            {t('mappers.form.cancel')}
          </Button>
          <Button type='button' onClick={onSubmit} disabled={pending || !catalog}>
            {mode === 'create' ? t('mappers.form.submit_create') : t('mappers.form.submit_save')}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
