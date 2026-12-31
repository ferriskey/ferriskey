import { Route, Routes } from 'react-router'
import PageCreatePolicyFeature from './feature/page-create-policy-feature'
import PagePoliciesOverviewFeature from './feature/page-policies-overview-feature'
import PagePolicyDetailFeature from './feature/page-policy-detail-feature'
import PoliciesAvailability from './feature/policies-availability'

export default function PagePolicies() {
  return (
    <Routes>
      <Route element={<PoliciesAvailability />}>
        <Route index element={<PagePoliciesOverviewFeature />} />
        <Route path='create' element={<PageCreatePolicyFeature />} />
        <Route path=':policy_id' element={<PagePolicyDetailFeature />} />
      </Route>
    </Routes>
  )
}
