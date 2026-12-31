import { useState } from 'react'
import { useParams } from 'react-router'
import { toast } from 'sonner'
import { useTranslation } from 'react-i18next'
import type { Schemas } from '@/api/api.client'
import {
  useGetBuiltinPolicySchema,
  useGetPolicySchema,
  useReplacePolicySchema,
} from '@/api/policy.api'
import { PageShell } from '@/components/kit'
import { BasicSpinner } from '@/components/ui/spinner'
import { apiErrorMessage } from '@/lib/api-error'
import type { RouterParams } from '@/routes/router'
import { isSchemaNamespace } from '../schema-namespace'
import PageSchema, { type SchemaDraft } from '../ui/page-schema'
import type { CedarCheck } from '../ui/cedar-editor'
import { refusedCheck } from './refused-check'

const STARTER: SchemaDraft = {
  namespace: 'App',
  source: `namespace App {
  entity Document;

  action read, write appliesTo {
    principal: [FerrisKey::User],
    resource: [Document],
  };
}
`,
}

const SCHEMA_FIELD = 'schema'

export default function PageSchemaFeature() {
  const { realm_name } = useParams<RouterParams>()
  const realm = realm_name ?? 'master'
  const { schema, isLoading, error } = useGetPolicySchema({ realm })

  if (isLoading || schema === undefined) {
    return (
      <PageShell>
        {error ? (
          <p role='alert' className='text-sm text-fk-danger'>
            {apiErrorMessage(error)}
          </p>
        ) : (
          <div className='flex justify-center py-16'>
            <BasicSpinner />
          </div>
        )}
      </PageShell>
    )
  }

  return <SchemaEditor key={realm} realm={realm} schema={schema} />
}

function SchemaEditor({ realm, schema }: { realm: string; schema: Schemas.SchemaBody | null }) {
  const { t } = useTranslation('policy')
  const { data: builtin } = useGetBuiltinPolicySchema({ realm })
  const { mutate: replaceSchema, isPending, error, reset } = useReplacePolicySchema()

  const saved: SchemaDraft = schema ?? STARTER
  const [draft, setDraft] = useState<SchemaDraft>({
    namespace: saved.namespace,
    source: saved.source,
  })
  const dirtyCount = [
    draft.namespace !== saved.namespace,
    draft.source !== saved.source,
  ].filter(Boolean).length
  // Nothing is saved yet: the starter can be kept as it is.
  const unsaved = schema === null || dirtyCount > 0
  const named = isSchemaNamespace(draft.namespace)

  const check = (): CedarCheck => {
    if (error) return refusedCheck(error, SCHEMA_FIELD)
    return { status: unsaved ? 'idle' : 'valid' }
  }

  const save = () =>
    replaceSchema(
      { path: { realm_name: realm }, body: draft },
      {
        onSuccess: ({ namespace, source }) => {
          setDraft({ namespace, source })
          toast.success(t('schema.toast.saved'))
        },
      }
    )

  return (
    <PageSchema
      draft={draft}
      builtinSource={builtin?.source}
      check={check()}
      namespaceError={named ? undefined : t('schema.namespace.invalid')}
      showSaveBar={unsaved}
      saveTitle={schema === null ? t('tabs.schema') : t('save.title', { count: dirtyCount })}
      canSave={named && draft.source.trim() !== '' && !isPending}
      onDraftChange={(change) => {
        reset()
        setDraft((current) => ({ ...current, ...change }))
      }}
      onCancel={
        dirtyCount > 0
          ? () => {
              reset()
              setDraft({ namespace: saved.namespace, source: saved.source })
            }
          : undefined
      }
      onSave={save}
    />
  )
}
