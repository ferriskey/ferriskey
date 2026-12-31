const POLICY_NAME = /^[A-Za-z0-9_.:-]{1,128}$/

export const isPolicyName = (value: string) => POLICY_NAME.test(value)
