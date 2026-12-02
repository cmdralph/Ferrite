TLS fixtures for tests/tls.rs. Test-only keys; never trust them elsewhere.

ca.cert.der           CN=Ferrite Test CA (P-256, CA:TRUE, valid until 2126)
localhost.cert.der    CN=localhost, SAN DNS:localhost, IP:127.0.0.1, IP:::1
localhost.key.der     its PKCS#8 private key
wrong.cert.der        CN=wrong.example, SAN DNS:wrong.example
wrong.key.der         its PKCS#8 private key

Regenerate with OpenSSL:

  openssl ecparam -name prime256v1 -genkey -noout -out ca.key
  openssl req -x509 -new -key ca.key -sha256 -days 36500 -subj "/CN=Ferrite Test CA" \
    -addext "basicConstraints=critical,CA:TRUE" \
    -addext "keyUsage=critical,keyCertSign,cRLSign" -out ca.pem
  # for each leaf (SAN as listed above):
  openssl ecparam -name prime256v1 -genkey -noout -out leaf.key
  printf "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1,IP:::1\n" > leaf.ext
  openssl req -new -key leaf.key -subj "/CN=localhost" -out leaf.csr
  openssl x509 -req -in leaf.csr -CA ca.pem -CAkey ca.key -CAcreateserial -sha256 \
    -days 36500 -extfile leaf.ext -out leaf.pem
  openssl x509 -in leaf.pem -outform DER -out localhost.cert.der
  openssl pkcs8 -topk8 -nocrypt -in leaf.key -outform DER -out localhost.key.der
  openssl x509 -in ca.pem -outform DER -out ca.cert.der
