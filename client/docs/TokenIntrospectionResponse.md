# TokenIntrospectionResponse

## Properties

Name | Type | Description | Notes
------------ | ------------- | ------------- | -------------
**active** | **bool** |  |
**aud** | Option<[**serde_json::Value**](serde_json::Value.md)> | Audience claim (string or array of strings per RFC 7662 §2.2) | [optional]
**azp** | Option<**String**> | Authorized party | [optional]
**client_id** | Option<**String**> |  | [optional]
**email** | Option<**String**> |  | [optional]
**exp** | Option<**i64**> |  | [optional]
**iat** | Option<**i64**> |  | [optional]
**iss** | Option<**String**> |  | [optional]
**jti** | Option<**String**> |  | [optional]
**nbf** | Option<**i64**> |  | [optional]
**preferred_username** | Option<**String**> |  | [optional]
**realm** | Option<**String**> |  | [optional]
**scope** | Option<**String**> |  | [optional]
**sid** | Option<**String**> | Session identifier | [optional]
**sub** | Option<**String**> |  | [optional]
**token_type** | Option<**String**> |  | [optional]
**username** | Option<**String**> |  | [optional]

[[Back to Model list]](../README.md#documentation-for-models) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to README]](../README.md)
