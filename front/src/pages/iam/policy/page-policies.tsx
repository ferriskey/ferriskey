import { Route, Routes } from 'react-router'
import PageCreatePolicyFeature from './feature/page-create-policy-feature'
import PagePoliciesOverviewFeature from './feature/page-policies-overview-feature'
import PagePolicyDetailFeature from './feature/page-policy-detail-feature'
import PageCreateTemplateFeature from './feature/page-create-template-feature'
import PagePolicyTestFeature from './feature/page-policy-test-feature'
import PageSchemaFeature from './feature/page-schema-feature'
import PageTemplateDetailFeature from './feature/page-template-detail-feature'
import PageTemplatesOverviewFeature from './feature/page-templates-overview-feature'
import PoliciesAvailability from './feature/policies-availability'

export default function PagePolicies() {
  return (
    <Routes>
      <Route element={<PoliciesAvailability />}>
        <Route index element={<PagePoliciesOverviewFeature />} />
        <Route path='create' element={<PageCreatePolicyFeature />} />
        <Route path='templates' element={<PageTemplatesOverviewFeature />} />
        <Route path='templates/create' element={<PageCreateTemplateFeature />} />
        <Route path='templates/:template_id' element={<PageTemplateDetailFeature />} />
        <Route path='schema' element={<PageSchemaFeature />} />
        <Route path='test' element={<PagePolicyTestFeature />} />
        <Route path=':policy_id' element={<PagePolicyDetailFeature />} />
      </Route>
    </Routes>
  )
}
