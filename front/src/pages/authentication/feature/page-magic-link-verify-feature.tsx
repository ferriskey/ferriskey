import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useLocation, useParams } from 'react-router'
import { useVerifyMagicLink } from '@/api/trident.api'
import { apiErrorMessage } from '@/lib/api-error'
import PageMagicLinkVerify from '../ui/page-magic-link-verify'
import { PortalLayoutWrapper } from '../components/portal-layout-wrapper'
import { AUTH_NAMESPACE, PORTAL_PAGE_TYPE } from '../constants'
import { followServerRedirect } from '@/lib/follow-server-redirect'

type VerifyStatus = 'loading' | 'error'

/**
 * Owns the magic-link verification above `<PortalLayoutWrapper>`, so the call and its outcome
 * survive a custom `magic_link_verify` tree replacing the fallback page. The wrapper reports the
 * error on the custom page and maps its submit button to a new attempt.
 */
export default function PageMagicLinkVerifyFeature() {
  const { realm_name } = useParams()
  const { t } = useTranslation(AUTH_NAMESPACE)
  const location = useLocation()
  const searchParams = useMemo(() => new URLSearchParams(location.search), [location.search])

  const tokenId = searchParams.get('token_id')
  const magicToken = searchParams.get('magic_token')
  const missingParams = !tokenId || !magicToken

  const [status, setStatus] = useState<VerifyStatus>(missingParams ? 'error' : 'loading')
  const [errorMessage, setErrorMessage] = useState<string | null>(
    missingParams ? t('magic_link.verify.missing_params') : null
  )

  const { mutateAsync: verifyMagicLink } = useVerifyMagicLink()
  const hasStartedVerification = useRef(false)

  const requestVerification = useCallback(
    (tokenId: string, magicToken: string) => {
      void verifyMagicLink({
        path: { realm_name: realm_name ?? 'master' },
        query: { token_id: tokenId, magic_token: magicToken },
      })
        .then((data) => {
          if (data.url) {
            followServerRedirect(data.url)
          } else {
            setErrorMessage(t('magic_link.verify.no_redirect'))
            setStatus('error')
          }
        })
        .catch((err: Error) => {
          setErrorMessage(apiErrorMessage(err, t('magic_link.verify.failed')))
          setStatus('error')
        })
    },
    [realm_name, t, verifyMagicLink]
  )

  useEffect(() => {
    if (!tokenId || !magicToken) return
    if (hasStartedVerification.current) return
    hasStartedVerification.current = true
    requestVerification(tokenId, magicToken)
  }, [magicToken, requestVerification, tokenId])

  const verifyAgain = () => {
    if (!tokenId || !magicToken) return
    setErrorMessage(null)
    setStatus('loading')
    requestVerification(tokenId, magicToken)
  }

  return (
    <PortalLayoutWrapper
      pageType={PORTAL_PAGE_TYPE.MAGIC_LINK_VERIFY}
      magicLinkVerify={{
        isVerifying: status === 'loading',
        errorMessage,
        onVerify: verifyAgain,
      }}
    >
      <PageMagicLinkVerify status={status} errorMessage={errorMessage} />
    </PortalLayoutWrapper>
  )
}
