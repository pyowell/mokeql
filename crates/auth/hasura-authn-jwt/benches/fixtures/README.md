# JWT bench fixtures: test-only keys and tokens

Test-only material for the JWT verification benches (`../iai_jwt_verify.rs`,
`../jwt_verify.rs`, ticket #153). No real key and no real token is here, and
none of this may be used anywhere but these benches.

| File | What |
| --- | --- |
| `rs256-2048.pub` | Public half of a 2048-bit RSA key, SPKI PEM |
| `rs256-2048.jwt` | A token signed RS256 with the private half of that key |
| `rs256-3072.pub` | Public half of a 3072-bit RSA key, SPKI PEM |
| `rs256-3072.jwt` | A token signed RS256 with the private half of that key |

The public keys end in `.pub`, not `.pem`, because `.github/boat/run` will not
send a worktree that holds a `.pem` file.

## How they were made

Regenerated on 2026-12-12 with OpenSSL 3.6 for the `mokeql.com` namespace (#33).
The equivalent OpenSSL commands are shown below.

1. `openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:<bits> -pkeyopt rsa_keygen_pubexp:65537`
   for 2048 and 3072 bits, then `openssl pkey -pubout` for the public half.
2. Each token is `base64url(header) . base64url(payload) . base64url(signature)`,
   the signature being `openssl dgst -sha256 -sign <private key>` (RSASSA-PKCS1-v1_5
   with SHA-256, which is RS256) over the first two parts. Both tokens carry
   the same header and payload, so only the key size differs:

   ```json
   {"alg":"RS256","typ":"JWT"}
   {"sub":"bench-user-0001","iss":"https://issuer.example.test","iat":1796688000,"exp":4102444800,
    "claims.jwt.mokeql.com":{"x-mokeql-default-role":"user","x-mokeql-allowed-roles":["user"],"x-mokeql-user-id":"1"}}
   ```

   `exp` is 2100-01-01, so the tokens do not expire under the benches. The
   claims sit in the default claims namespace (`mokeql_brand::JWT_DEFAULT_NAMESPACE`).
3. Each signature was checked with `openssl dgst -sha256 -verify` against the
   public key. The private keys existed only in memory and were discarded.
   New tokens need a new key pair.
