import type { Schemas } from '@/api/api.client'
import type { ObjectKind } from '@/components/kit'
import {
  inferApplicationType,
  type ApplicationType,
} from '@/pages/ciam/applications/infer-application-type'

const KIND_BY_TYPE: Record<ApplicationType, ObjectKind> = {
  native: 'mobile',
  spa: 'client',
  web: 'client',
  m2m: 'service',
  device: 'cli',
}

export const clientObjectKind = (client: Schemas.Client): ObjectKind =>
  KIND_BY_TYPE[inferApplicationType(client)]
