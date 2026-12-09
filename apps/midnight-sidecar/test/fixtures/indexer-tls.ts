// A self-signed certificate for indexer.nightmail.invalid and its key, for the TLS tests through the stand-in bridge
// (test/egress.test.ts). Made for these tests only: it guards nothing.
export const CERT = `
-----BEGIN CERTIFICATE-----
MIIBxjCCAWugAwIBAgIUI+A4/kh+ArxN+Y8msDKs93s3VhIwCgYIKoZIzj0EAwIw
JDEiMCAGA1UEAwwZaW5kZXhlci5uaWdodG1haWwuaW52YWxpZDAgFw0yNjEyMDkx
NzU3MjRaGA8yMTI2MTExNTE3NTcyNFowJDEiMCAGA1UEAwwZaW5kZXhlci5uaWdo
dG1haWwuaW52YWxpZDBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABIdtMbMHSrCH
P//L2G8vVcabBhBPL+bdEHK+iFpNct2euobPsnsIQejTS7mymBKoPzQ0DH1p0f5+
1yhK6SD1WUSjeTB3MB0GA1UdDgQWBBSs+VFhwAwlLvx6k6eGg9DvG5v++DAfBgNV
HSMEGDAWgBSs+VFhwAwlLvx6k6eGg9DvG5v++DAPBgNVHRMBAf8EBTADAQH/MCQG
A1UdEQQdMBuCGWluZGV4ZXIubmlnaHRtYWlsLmludmFsaWQwCgYIKoZIzj0EAwID
SQAwRgIhAM/mRxbKDhzlbckRCvTqNjgbzGPE0veSBYVVgJKUY7yQAiEAmxRvzonG
x/UvhNfJfOqyQLznvL6noOZTLGLJy9ZlQzY=
-----END CERTIFICATE-----
`;

export const KEY = `
-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgA5VkLEuV5oKPXFLw
YENTpzJTbwKY5Fjwqv+7y2JwgFuhRANCAASHbTGzB0qwhz//y9hvL1XGmwYQTy/m
3RByvohaTXLdnrqGz7J7CEHo00u5spgSqD80NAx9adH+ftcoSukg9VlE
-----END PRIVATE KEY-----
`;
