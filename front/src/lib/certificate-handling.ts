export type CertificateHandling = 'unknown' | 'on' | 'off'

const CERTIFICATE_METHOD = 'tls_client_auth'

export const certificateHandling = (
  metadata: { token_endpoint_auth_methods_supported?: readonly string[] } | undefined
): CertificateHandling => {
  if (!metadata) return 'unknown'

  return metadata.token_endpoint_auth_methods_supported?.includes(CERTIFICATE_METHOD) ? 'on' : 'off'
}
