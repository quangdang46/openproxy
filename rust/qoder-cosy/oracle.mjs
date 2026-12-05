// Deterministic oracle for `open-sse/shared/qoder/cosy.js` — used ONLY by
// `rust-anything record`/`diff`/`parity` harnesses. Business logic is a
// verbatim copy of the original; the three nondeterminism sources take an
// optional trailing `entropy` argument instead of OS randomness:
//
//   entropy = {
//     uuids:    [string, ...]  consumed in call order by uuidv4()
//     now:      <epoch ms>     returned by the Date.now() read
//     rsaBytes: [u8, ...]      PKCS#1 v1.5 PS bytes for publicEncrypt
//   }
//
// When `entropy` (or the relevant field) is absent the real OS source is
// used, exactly like the original. The RSA path mirrors RFC 8017 RSAEP:
// EM = 0x00 || 0x02 || PS || 0x00 || M, c = EM^e mod n (n/e extracted from
// QODER_RSA_PUBLIC_KEY, k = 128).

import crypto from "crypto";

import {
  QODER_CLIENT_TYPE,
  QODER_DATA_POLICY,
  QODER_IDE_VERSION,
  QODER_LOGIN_VERSION,
  QODER_MACHINE_OS,
  QODER_MACHINE_TYPE,
  QODER_RSA_PUBLIC_KEY,
} from "../../js/9router/open-sse/shared/qoder/constants.js";

// --- deterministic entropy ---------------------------------------------------

function nextUuid(ent) {
  const q = ent && ent.uuids;
  if (Array.isArray(q) && q.length > 0) return q.shift();
  return crypto.randomUUID();
}

function nowMs(ent) {
  const n = ent && ent.now;
  return typeof n === "number" && Number.isFinite(n) ? n : Date.now();
}

// RSA public key material (JWK export of QODER_RSA_PUBLIC_KEY).
const RSA_N = BigInt(
  "0xc0f22307e5cd362e296bb04470f6de8fbf935ce24e8fcf511a0e2701329769c4a76e499bb938036a52af1eaf818cf79a2600620e3ce87e371d2ca6d85803606a1b3fa5e874643c9ed2db7e85673ef7227fca56e2e7c08f0927609bb896a9f24be1782099a66016a5bfdc3f1ff756bfc9e88d7b5dc5be30bf45a0223a00ebcecf",
);
const RSA_E = 65537n;
const RSA_K = 128;

function modPow(base, exp, mod) {
  let result = 1n;
  let b = base % mod;
  let e = exp;
  while (e > 0n) {
    if (e & 1n) result = (result * b) % mod;
    b = (b * b) % mod;
    e >>= 1n;
  }
  return result;
}

function detRsaEncryptB64(msgBytes, psBytes) {
  const psLen = RSA_K - 3 - msgBytes.length;
  const ps = (psBytes || []).slice(0, psLen);
  const em = Buffer.concat([
    Buffer.from([0x00, 0x02]),
    Buffer.from(ps),
    Buffer.from([0x00]),
    Buffer.from(msgBytes),
  ]);
  let m = 0n;
  for (const byte of em) m = (m << 8n) | BigInt(byte);
  let c = modPow(m, RSA_E, RSA_N);
  const out = Buffer.alloc(RSA_K);
  for (let i = RSA_K - 1; i >= 0; i--) {
    out[i] = Number(c & 0xffn);
    c >>= 8n;
  }
  return out.toString("base64");
}

function rsaEncryptBase64(data, ent) {
  const msg = Buffer.from(data, "utf8");
  const ps = ent && ent.rsaBytes;
  if (Array.isArray(ps) && ps.length > 0) {
    return detRsaEncryptB64(msg, ps);
  }
  const encrypted = crypto.publicEncrypt(
    { key: QODER_RSA_PUBLIC_KEY, padding: crypto.constants.RSA_PKCS1_PADDING },
    msg,
  );
  return encrypted.toString("base64");
}

// --- verbatim port of cosy.js -----------------------------------------------

function generateAesKey(ent) {
  return nextUuid(ent).slice(0, 16);
}

function pkcs7Pad(data, blockSize) {
  const padding = blockSize - (data.length % blockSize);
  const padded = Buffer.alloc(data.length + padding, padding);
  data.copy(padded, 0);
  return padded;
}

function aesEncryptCbcBase64(plaintext, keyStr) {
  const keyBytes = Buffer.from(keyStr, "utf8");
  if (keyBytes.length !== 16) {
    throw new Error(`aes key must be 16 bytes, got ${keyBytes.length}`);
  }
  const iv = keyBytes.subarray(0, 16);
  const cipher = crypto.createCipheriv("aes-128-cbc", keyBytes, iv);
  cipher.setAutoPadding(false);
  const padded = pkcs7Pad(Buffer.from(plaintext, "utf8"), 16);
  const encrypted = Buffer.concat([cipher.update(padded), cipher.final()]);
  return encrypted.toString("base64");
}

function encryptUserInfo(userInfo, ent) {
  const aesKey = generateAesKey(ent);
  const plaintext = JSON.stringify(userInfo);
  const infoB64 = aesEncryptCbcBase64(plaintext, aesKey);
  const cosyKeyB64 = rsaEncryptBase64(aesKey, ent);
  return { cosyKey: cosyKeyB64, info: infoB64 };
}

function md5Hex(input) {
  return crypto.createHash("md5").update(input).digest("hex");
}

function computeSigPath(requestUrl) {
  let pathname;
  try {
    pathname = new URL(requestUrl).pathname || "";
  } catch {
    return "";
  }
  if (pathname.startsWith("/algo")) {
    return pathname.slice("/algo".length);
  }
  return pathname;
}

export function generateMachineId(ent) {
  return nextUuid(ent);
}

export function deriveMachineId(seed, ent) {
  if (!seed) return generateMachineId(ent);
  const h = crypto.createHash("sha256").update(`qoder-machine\0${seed}`).digest("hex");
  return [
    h.slice(0, 8),
    h.slice(8, 12),
    `5${h.slice(13, 16)}`,
    `a${h.slice(17, 20)}`,
    h.slice(20, 32),
  ].join("-");
}

export function buildCosyHeaders(body, requestUrl, creds, ent) {
  if (!creds?.userId) throw new Error("cosy: user id is empty");
  if (!creds?.authToken) throw new Error("cosy: auth token is empty");

  const bodyBuf = Buffer.isBuffer(body)
    ? body
    : typeof body === "string"
      ? Buffer.from(body, "latin1")
      : Buffer.from(body || []);

  const { cosyKey, info } = encryptUserInfo(
    {
      uid: creds.userId,
      security_oauth_token: creds.authToken,
      name: creds.name || "",
      aid: "",
      email: creds.email || "",
    },
    ent,
  );

  const timestamp = String(Math.floor(nowMs(ent) / 1000));
  const requestId = nextUuid(ent);

  const payloadJson = JSON.stringify({
    version: "v1",
    requestId,
    info,
    cosyVersion: QODER_IDE_VERSION,
    ideVersion: "",
  });
  const payloadB64 = Buffer.from(payloadJson, "utf8").toString("base64");

  const sigPath = computeSigPath(requestUrl);
  const sigInput = `${payloadB64}\n${cosyKey}\n${timestamp}\n${bodyBuf.toString("latin1")}\n${sigPath}`;
  const sig = md5Hex(Buffer.from(sigInput, "latin1"));

  const machineId = creds.machineId || generateMachineId(ent);
  const bodyHash = md5Hex(bodyBuf);
  const bodyLength = String(bodyBuf.length);

  return {
    Authorization: `Bearer COSY.${payloadB64}.${sig}`,
    "Cosy-Key": cosyKey,
    "Cosy-User": creds.userId,
    "Cosy-Date": timestamp,
    "Cosy-Version": QODER_IDE_VERSION,
    "Cosy-Machineid": machineId,
    "Cosy-Machinetoken": machineId,
    "Cosy-Machinetype": QODER_MACHINE_TYPE,
    "Cosy-Machineos": QODER_MACHINE_OS,
    "Cosy-Clienttype": QODER_CLIENT_TYPE,
    "Cosy-Clientip": "127.0.0.1",
    "Cosy-Bodyhash": bodyHash,
    "Cosy-Bodylength": bodyLength,
    "Cosy-Sigpath": sigPath,
    "Cosy-Data-Policy": QODER_DATA_POLICY,
    "Cosy-Organization-Id": "",
    "Cosy-Organization-Tags": "",
    "Login-Version": QODER_LOGIN_VERSION,
    "X-Request-Id": nextUuid(ent),
  };
}
