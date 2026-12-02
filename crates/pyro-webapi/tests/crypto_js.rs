//! SubtleCrypto with CryptoKey (symmetric and asymmetric algorithms, spec
//! error names, structured clone), CompressionStream/DecompressionStream,
//! navigator.storage, and the streams, FileReader and CryptoKey globals of
//! dedicated workers.
use crate::support;
use pyro_webapi::join_stopped;
use std::time::Duration;
use support::network::*;

/// Runs `body` (an async function body that returns a string) and returns
/// what it resolved to, or `ERROR <name>: <message>`.
fn run(env: &Env, body: &str) -> String {
    env.eval(&format!(
        r#"globalThis.state='pending';
        globalThis.hex=(b)=>[...new Uint8Array(b)].map(x=>x.toString(16).padStart(2,'0')).join('');
        globalThis.unhex=(h)=>new Uint8Array(h.match(/../g).map(x=>parseInt(x,16)));
        globalThis.fails=async(p)=>{{try{{await p;return 'resolved'}}catch(e){{return e.name}}}};
        (async()=>{{ {body} }})().then(v=>state=String(v),e=>state='ERROR '+e.name+': '+e.message);"#
    ));
    env.until("state!=='pending'");
    env.eval("state")
}

#[test]
fn crypto_key_is_a_lazy_global_with_cached_slots() {
    let server = Server::new();
    let env = Env::new(&server.url);
    assert_eq!(env.eval("(d => typeof (d.get || d.value) === 'function' && !d.enumerable)(Object.getOwnPropertyDescriptor(globalThis,'CryptoKey'))"), "true");
    let out = run(
        &env,
        r#"const out=[typeof CryptoKey, 'value' in Object.getOwnPropertyDescriptor(globalThis,'CryptoKey')];
        try { new CryptoKey(); } catch (e) { out.push(e.name); }
        const key=await crypto.subtle.generateKey({name:'AES-CTR',length:256},true,['encrypt']);
        out.push(key instanceof CryptoKey, Object.prototype.toString.call(key), key.type, key.extractable,
          key.algorithm===key.algorithm, key.usages===key.usages, JSON.stringify(key.algorithm), key.usages.join());
        out.push(Object.keys(CryptoKey.prototype).join());
        out.push(crypto.subtle.importKey.length, crypto.subtle.unwrapKey.length, crypto.subtle.deriveBits.length);
        out.push(CryptoKey.length);
        return out.join('|');"#,
    );
    assert_eq!(
        out,
        "function|true|TypeError|true|[object CryptoKey]|secret|true|true|true|{\"name\":\"AES-CTR\",\"length\":256}|encrypt|type,extractable,algorithm,usages|5|7|2|0"
    );
}

#[test]
fn hmac_aes_and_key_derivation_match_reference_vectors() {
    let server = Server::new();
    let env = Env::new(&server.url);
    let out = run(
        &env,
        r#"const s=crypto.subtle, te=new TextEncoder(), out=[];
        // RFC 4231 test case 2.
        const hk=await s.importKey('raw',te.encode('Jefe'),{name:'HMAC',hash:'SHA-256'},true,['sign','verify']);
        const mac=await s.sign('HMAC',hk,te.encode('what do ya want for nothing?'));
        out.push(hex(mac), await s.verify('HMAC',hk,mac,te.encode('what do ya want for nothing?')),
          await s.verify('HMAC',hk,mac,te.encode('x')), hk.algorithm.length, hk.algorithm.hash.name);
        // RFC 3394 4.1 (AES-KW wrapping a raw AES key).
        const kek=await s.importKey('raw',unhex('000102030405060708090a0b0c0d0e0f'),'AES-KW',false,['wrapKey','unwrapKey']);
        const inner=await s.importKey('raw',unhex('00112233445566778899aabbccddeeff'),'AES-CBC',true,['encrypt']);
        const wrapped=await s.wrapKey('raw',inner,kek,'AES-KW');
        out.push(hex(wrapped));
        const back=await s.unwrapKey('raw',wrapped,kek,'AES-KW','AES-CBC',true,['decrypt']);
        out.push(hex(await s.exportKey('raw',back)), back.usages.join());
        // AES-GCM (GCM spec test case 3), CBC and CTR round trips.
        const gk=await s.importKey('raw',unhex('feffe9928665731c6d6a8f9467308308'),'AES-GCM',true,['encrypt','decrypt']);
        const iv=unhex('cafebabefacedbaddecaf888');
        const pt=unhex('d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b391aafd255');
        const ct=await s.encrypt({name:'AES-GCM',iv},gk,pt);
        out.push(hex(ct).slice(-32), hex(await s.decrypt({name:'AES-GCM',iv},gk,ct))===hex(pt));
        out.push(await fails(s.decrypt({name:'AES-GCM',iv,additionalData:new Uint8Array([1])},gk,ct)));
        out.push(new Uint8Array(await s.encrypt({name:'AES-GCM',iv,tagLength:96},gk,pt)).length-pt.length);
        const cbc=await s.generateKey({name:'AES-CBC',length:128},false,['encrypt','decrypt']);
        const civ=new Uint8Array(16);
        const cc=await s.encrypt({name:'AES-CBC',iv:civ},cbc,te.encode('sixteen bytes!!!'));
        out.push(cc.byteLength, new TextDecoder().decode(await s.decrypt({name:'AES-CBC',iv:civ},cbc,cc)));
        const ctr=await s.generateKey({name:'AES-CTR',length:192},false,['encrypt','decrypt']);
        const counter=new Uint8Array(16);
        const xc=await s.encrypt({name:'AES-CTR',counter,length:64},ctr,te.encode('ctr'));
        out.push(new TextDecoder().decode(await s.decrypt({name:'AES-CTR',counter,length:64},ctr,xc)));
        // RFC 6070 #2 and RFC 5869 #1.
        const pw=await s.importKey('raw',te.encode('password'),'PBKDF2',false,['deriveBits']);
        out.push(hex(await s.deriveBits({name:'PBKDF2',hash:'SHA-1',salt:te.encode('salt'),iterations:2},pw,160)));
        const ikm=await s.importKey('raw',unhex('0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b'),'HKDF',false,['deriveBits','deriveKey']);
        const hkdf={name:'HKDF',hash:'SHA-256',salt:unhex('000102030405060708090a0b0c'),info:unhex('f0f1f2f3f4f5f6f7f8f9')};
        out.push(hex(await s.deriveBits(hkdf,ikm,336)));
        // MSAL's cache key: HKDF -> AES-GCM, then encrypt/decrypt.
        const derived=await s.deriveKey(hkdf,ikm,{name:'AES-GCM',length:256},false,['encrypt','decrypt']);
        const enc=await s.encrypt({name:'AES-GCM',iv},derived,te.encode('cache'));
        out.push(JSON.stringify(derived.algorithm), new TextDecoder().decode(await s.decrypt({name:'AES-GCM',iv},derived,enc)));
        return out.join('|');"#,
    );
    let expected = [
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
        "true",
        "false",
        "32",
        "SHA-256",
        "1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5",
        "00112233445566778899aabbccddeeff",
        "decrypt",
        "4d5c2af327cd64a62cf35abd2ba6fab4",
        "true",
        "OperationError",
        "12",
        "32",
        "sixteen bytes!!!",
        "ctr",
        "ea6c014dc72d6f8ccd1ed92ace1d41f0d8de8957",
        "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865",
        "{\"name\":\"AES-GCM\",\"length\":256}",
        "cache",
    ];
    assert_eq!(out, expected.join("|"));
}

#[test]
fn keccak_digests_and_kmac_match_reference_vectors() {
    let server = Server::new();
    let env = Env::new(&server.url);
    let out = run(
        &env,
        r#"const s=crypto.subtle, te=new TextEncoder(), out=[];
        out.push(hex(await s.digest('SHA3-256',te.encode('abc'))));
        // RFC 9861: KT128 and TurboSHAKE128 of the empty message.
        out.push(hex(await s.digest({name:'KT128',outputLength:256},new Uint8Array(0))));
        out.push(hex(await s.digest({name:'TurboSHAKE128',outputLength:256},new Uint8Array(0))));
        // SP 800-185 cSHAKE sample 1 and KMAC sample 1.
        out.push(hex(await s.digest({name:'cSHAKE128',outputLength:256,customization:te.encode('Email Signature')},new Uint8Array([0,1,2,3]))));
        const key=await s.importKey('raw-secret',unhex('404142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f'),'KMAC128',true,['sign','verify']);
        const mac=await s.sign({name:'KMAC128',outputLength:256},key,new Uint8Array([0,1,2,3]));
        out.push(hex(mac), await s.verify({name:'KMAC128',outputLength:256},key,mac,new Uint8Array([0,1,2,3])),
          await s.verify({name:'KMAC128',outputLength:512},key,mac,new Uint8Array([0,1,2,3])),
          key.algorithm.length, (await s.exportKey('jwk',key)).alg);
        out.push(await fails(s.digest({name:'cSHAKE128'},new Uint8Array(0))), await fails(s.digest({name:'SHA3-224'},new Uint8Array(0))),
          await fails(s.importKey('raw',new Uint8Array(16),{name:'HMAC',hash:'SHA3-256'},false,['sign'])));
        return out.join('|');"#,
    );
    assert_eq!(
        out,
        "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532|\
         1ac2d450fc3b4205d19da7bfca1b37513c0803577ac7167f06fe2ce1f0ef39e5|\
         1e415f1c5983aff2169217277d17bb538cd945a397ddec541f1ce41af2c1b74c|\
         c1c36925b6409a04f1b504fcbca9d82b4017277cb5ed2b2065fc1d3814d5aaf5|\
         e5780b0d3ea6f7d3a429c5706aa43a00fadbd7d49628839e3187243f456ee14e|true|false|256|K128|\
         TypeError|NotSupportedError|NotSupportedError"
    );
}

#[test]
fn aes_ocb_matches_rfc_7253_and_rejects_bad_parameters() {
    let server = Server::new();
    let env = Env::new(&server.url);
    let out = run(
        &env,
        r#"const s=crypto.subtle, out=[];
        const key=await s.importKey('raw-secret',unhex('000102030405060708090a0b0c0d0e0f'),'AES-OCB',true,['encrypt','decrypt']);
        const iv=unhex('bbaa99887766554433221101'), ad=unhex('0001020304050607'), alg={name:'AES-OCB',iv,additionalData:ad,tagLength:128};
        const sealed=await s.encrypt(alg,key,ad);
        out.push(hex(sealed), hex(await s.decrypt(alg,key,sealed)), key.algorithm.length, (await s.exportKey('jwk',key)).alg);
        const forged=new Uint8Array(sealed); forged[0]^=1;
        out.push(await fails(s.decrypt(alg,key,forged)), await fails(s.decrypt(alg,key,sealed.slice(0,8))),
          await fails(s.encrypt({...alg,iv:new Uint8Array(16)},key,ad)), await fails(s.encrypt({...alg,tagLength:95},key,ad)),
          await fails(s.importKey('raw',new Uint8Array(16),'AES-OCB',true,['encrypt'])));
        return out.join('|');"#,
    );
    assert_eq!(
        out,
        "6820b3657b6f615a5725bda0d3b4eb3a257c9af1f8f03009|0001020304050607|128|A128OCB|\
         OperationError|OperationError|OperationError|OperationError|NotSupportedError"
    );
}

#[test]
fn subtle_reports_spec_error_names_in_spec_order() {
    let server = Server::new();
    let env = Env::new(&server.url);
    let out = run(
        &env,
        r#"const s=crypto.subtle, out=[];
        const raw=new Uint8Array(16);
        // Names match ASCII case-insensitively only (U+212A KELVIN SIGN is not K).
        out.push(await fails(s.generateKey({name:'AES-KW',length:256},false,['wrapKey'])));
        out.push((await s.generateKey({name:'aes-kw',length:128},false,['wrapKey'])).algorithm.name);
        out.push(await fails(s.generateKey({},false,['sign'])));
        out.push(await fails(s.generateKey({name:'HMAC',hash:'MD5'},false,['sign'])));
        out.push(await fails(s.generateKey({name:'AES-GCM',length:64},false,['encrypt'])));
        out.push(await fails(s.generateKey({name:'AES-GCM',length:2**32+128},false,['encrypt'])));
        out.push(await fails(s.generateKey({name:'AES-GCM',length:128},false,['sign'])));
        out.push(await fails(s.generateKey({name:'AES-GCM',length:128},false,[])));
        out.push(await fails(s.generateKey({name:'ECDSA',namedCurve:'P-512'},false,['sign'])));
        out.push(await fails(s.importKey('raw',raw,'AES-GCM',false,['encrypt','bogus'])));
        out.push(await fails(s.importKey('raw',new Uint8Array(15),'AES-GCM',false,['encrypt'])));
        out.push(await fails(s.importKey('spki',raw,'AES-GCM',false,['encrypt'])));
        out.push(await fails(s.importKey('jwk',raw,'AES-GCM',false,['encrypt'])));
        out.push(await fails(s.importKey('jwk',{kty:'oct',k:'AAAAAAAAAAAAAAAAAAAAAA',alg:'A256GCM'},'AES-GCM',false,['encrypt'])));
        out.push(await fails(s.importKey('raw',raw,'PBKDF2',true,['deriveBits'])));
        const hkdf=await s.importKey('raw',new Uint8Array(),'HKDF',false,['deriveBits']);
        out.push(await fails(s.exportKey('raw',hkdf)));
        const aes=await s.importKey('raw',raw,'AES-CBC',false,['encrypt']);
        out.push(await fails(s.exportKey('raw',aes)));
        out.push(await fails(s.encrypt({name:'AES-GCM',iv:raw},aes,raw)));
        out.push(await fails(s.decrypt({name:'AES-CBC',iv:raw},aes,raw)));
        out.push(await fails(s.encrypt({name:'AES-CBC',iv:new Uint8Array(8)},aes,raw)));
        out.push(await fails(s.encrypt({name:'AES-CBC'},aes,raw)));
        out.push(await fails(s.encrypt({name:'AES-CBC',iv:raw},{},raw)));
        out.push(await fails(s.deriveBits({name:'HKDF',hash:'SHA-256',salt:raw,info:raw},hkdf)));
        out.push(await fails(s.deriveBits({name:'HKDF',hash:'SHA-256',salt:raw,info:raw},hkdf,NaN)));
        out.push((await s.deriveBits({name:'HKDF',hash:'SHA-256',salt:raw,info:raw},hkdf,0)).byteLength);
        out.push(await fails(s.importKey('raw',raw,'AES-GCM',false)));
        // The hash is normalized after the dictionary: a missing salt comes first.
        out.push(await fails(s.deriveBits({name:'HKDF',hash:'SHA-999',info:raw},hkdf,256)));
        out.push(await fails(s.deriveBits({name:'HKDF',hash:'SHA-999',info:raw,salt:raw},hkdf,256)));
        // Enumerable Object.prototype members are not algorithm names.
        Object.prototype.FAKE='';
        out.push(await fails(s.generateKey({name:'HMAC',hash:'FAKE'},false,['sign'])), await fails(s.generateKey('FAKE',false,['sign'])));
        delete Object.prototype.FAKE;
        // Key data is copied after the algorithm is normalized.
        const data=new Uint8Array(16); data[0]=9;
        const key=await s.importKey('raw',data,{get name(){data[0]=1;return 'AES-GCM'}},true,['encrypt']);
        out.push(new Uint8Array(await s.exportKey('raw',key))[0]);
        return out.join('|');"#,
    );
    let expected = [
        "NotSupportedError",
        "AES-KW",
        "TypeError",
        "NotSupportedError",
        "OperationError",
        "TypeError",
        "SyntaxError",
        "SyntaxError",
        "NotSupportedError",
        "TypeError",
        "DataError",
        "NotSupportedError",
        "TypeError",
        "DataError",
        "SyntaxError",
        "NotSupportedError",
        "InvalidAccessError",
        "InvalidAccessError",
        "InvalidAccessError",
        "OperationError",
        "TypeError",
        "TypeError",
        "OperationError",
        "TypeError",
        "0",
        "TypeError",
        "TypeError",
        "NotSupportedError",
        "NotSupportedError",
        "NotSupportedError",
        "1",
    ];
    assert_eq!(out, expected.join("|"));
}

#[test]
fn asymmetric_algorithms_sign_derive_and_round_trip_keys() {
    let server = Server::new();
    let env = Env::new(&server.url);
    let out = run(
        &env,
        r#"const s=crypto.subtle, te=new TextEncoder(), out=[], msg=te.encode('message');
        for (const namedCurve of ['P-256','P-384','P-521']) {
          const pair=await s.generateKey({name:'ECDSA',namedCurve},true,['sign','verify']);
          const sig=await s.sign({name:'ECDSA',hash:'SHA-384'},pair.privateKey,msg);
          const jwk=await s.exportKey('jwk',pair.publicKey);
          const pub=await s.importKey('jwk',jwk,{name:'ECDSA',namedCurve},false,['verify']);
          const spki=await s.importKey('spki',await s.exportKey('spki',pair.publicKey),{name:'ECDSA',namedCurve},false,['verify']);
          out.push(namedCurve+':'+sig.byteLength+':'+(await s.verify({name:'ECDSA',hash:'SHA-384'},pub,sig,msg))
            +':'+(await s.verify({name:'ECDSA',hash:'SHA-384'},spki,sig,te.encode('other')))+':'+jwk.kty+jwk.crv+Object.keys(jwk).join(','));
        }
        const a=await s.generateKey({name:'ECDH',namedCurve:'P-256'},false,['deriveBits']);
        const b=await s.generateKey({name:'ECDH',namedCurve:'P-256'},false,['deriveBits']);
        const ab=await s.deriveBits({name:'ECDH',public:b.publicKey},a.privateKey,256);
        const ba=await s.deriveBits({name:'ECDH',public:a.publicKey},b.privateKey,null);
        out.push(hex(ab)===hex(ba), new Uint8Array(await s.deriveBits({name:'ECDH',public:b.publicKey},a.privateKey,230)).length,
          a.publicKey.usages.length, await fails(s.deriveBits({name:'ECDH',public:b.publicKey},a.privateKey,512)));
        // RFC 8032 7.1 test 1.
        const seed='9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60';
        const edPriv=await s.importKey('pkcs8',unhex('302e020100300506032b657004220420'+seed),'Ed25519',true,['sign']);
        const edSig=await s.sign('Ed25519',edPriv,new Uint8Array());
        const edJwk=await s.exportKey('jwk',edPriv);
        const edPub=await s.importKey('raw',unhex('d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a'),'Ed25519',true,['verify']);
        out.push(hex(edSig), await s.verify('Ed25519',edPub,edSig,new Uint8Array()), edJwk.alg+edJwk.crv+edJwk.kty,
          hex(await s.exportKey('pkcs8',edPriv)).endsWith(seed));
        // RFC 7748 6.1.
        const xPriv=await s.importKey('pkcs8',unhex('302e020100300506032b656e04220420'+'77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a'),'X25519',false,['deriveBits']);
        const xPub=await s.importKey('raw',unhex('de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f'),'X25519',true,[]);
        out.push(hex(await s.deriveBits({name:'X25519',public:xPub},xPriv,256)));
        out.push(await fails(s.importKey('raw',new Uint8Array(32),'X25519',true,['deriveBits'])));
        // RSA: generation, signatures, OAEP and JWK round trips.
        const rsa={modulusLength:1024,publicExponent:new Uint8Array([1,0,1]),hash:'SHA-256'};
        const pss=await s.generateKey({name:'RSA-PSS',...rsa},true,['sign','verify']);
        const psig=await s.sign({name:'RSA-PSS',saltLength:32},pss.privateKey,msg);
        out.push(pss.publicKey.algorithm.modulusLength, hex(pss.publicKey.algorithm.publicExponent), pss.privateKey.algorithm.hash.name,
          await s.verify({name:'RSA-PSS',saltLength:32},pss.publicKey,psig,msg));
        const pkcs=await s.generateKey({name:'RSASSA-PKCS1-v1_5',...rsa},true,['sign','verify']);
        const ksig=await s.sign('RSASSA-PKCS1-v1_5',pkcs.privateKey,msg);
        const pjwk=await s.exportKey('jwk',pkcs.privateKey);
        const reimported=await s.importKey('jwk',pjwk,{name:'RSASSA-PKCS1-v1_5',hash:'SHA-256'},true,['sign']);
        const ksig2=await s.sign('RSASSA-PKCS1-v1_5',reimported,msg);
        const pubFromSpki=await s.importKey('spki',await s.exportKey('spki',pkcs.publicKey),{name:'RSASSA-PKCS1-v1_5',hash:'SHA-256'},true,['verify']);
        out.push(pjwk.alg, hex(ksig)===hex(ksig2), await s.verify('RSASSA-PKCS1-v1_5',pubFromSpki,ksig,msg));
        out.push(await fails(s.sign('RSASSA-PKCS1-v1_5',pkcs.publicKey,msg)));
        const oaep=await s.generateKey({name:'RSA-OAEP',...rsa},false,['encrypt','decrypt']);
        const oc=await s.encrypt({name:'RSA-OAEP',label:te.encode('l')},oaep.publicKey,te.encode('secret'));
        out.push(new TextDecoder().decode(await s.decrypt({name:'RSA-OAEP',label:te.encode('l')},oaep.privateKey,oc)),
          oaep.publicKey.usages.join(), oaep.privateKey.usages.join(), oaep.publicKey.extractable);
        out.push(await fails(s.generateKey({name:'RSA-OAEP',...rsa,publicExponent:new Uint8Array([1,0,0])},false,['encrypt'])));
        return out.join('|');"#,
    );
    let expected = [
        "P-256:64:true:false:ECP-256crv,ext,key_ops,kty,x,y",
        "P-384:96:true:false:ECP-384crv,ext,key_ops,kty,x,y",
        "P-521:132:true:false:ECP-521crv,ext,key_ops,kty,x,y",
        "true",
        "29",
        "0",
        "OperationError",
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        "true",
        "Ed25519Ed25519OKP",
        "true",
        "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742",
        "SyntaxError",
        "1024",
        "010001",
        "SHA-256",
        "true",
        "RS256",
        "true",
        "true",
        "InvalidAccessError",
        "secret",
        "encrypt",
        "decrypt",
        "true",
        "OperationError",
    ];
    assert_eq!(out, expected.join("|"));
}

/// The WPT RSA vectors (one 2048-bit key) that rsa.rs's unit tests use.
#[path = "../../pyro-webapi-crypto/src/rsa/kat.rs"]
#[allow(dead_code)]
mod rsa_kat;

#[test]
fn rsa_matches_known_answers_through_subtle() {
    let server = Server::new();
    let env = Env::new(&server.url);
    let body = format!(
        r#"const s=crypto.subtle, out=[];
        const pkcs8=unhex('{pkcs8}'), spki=unhex('{spki}'), msg=unhex('{signed}');
        const pkcsAlg={{name:'RSASSA-PKCS1-v1_5',hash:'SHA-256'}}, pssAlg={{name:'RSA-PSS',hash:'SHA-256'}};
        const pkcsKey=await s.importKey('pkcs8',pkcs8,pkcsAlg,true,['sign']);
        const pkcsSig=await s.sign('RSASSA-PKCS1-v1_5',pkcsKey,msg);
        const pkcsPub=await s.importKey('spki',spki,pkcsAlg,true,['verify']);
        out.push(hex(pkcsSig)==='{pkcs1}', await s.verify('RSASSA-PKCS1-v1_5',pkcsPub,unhex('{pkcs1}'),msg),
          pkcsKey.algorithm.modulusLength, hex(await s.exportKey('pkcs8',pkcsKey))===hex(pkcs8));
        // The JWK round trip keeps every member, so it signs identically.
        const jwk=await s.exportKey('jwk',pkcsKey);
        const fromJwk=await s.importKey('jwk',jwk,pkcsAlg,true,['sign']);
        out.push(hex(await s.sign('RSASSA-PKCS1-v1_5',fromJwk,msg))==='{pkcs1}', hex(await s.exportKey('pkcs8',fromJwk))===hex(pkcs8));
        const badJwk={{...jwk,dp:jwk.dq}};
        out.push(await fails(s.importKey('jwk',badJwk,pkcsAlg,true,['sign'])));
        out.push(await fails(s.importKey('pkcs8',pkcs8.slice(0,-1),pkcsAlg,true,['sign'])));
        // saltLength 0 makes RSA-PSS deterministic.
        const pssKey=await s.importKey('pkcs8',pkcs8,pssAlg,false,['sign']);
        const pssPub=await s.importKey('spki',spki,pssAlg,false,['verify']);
        out.push(hex(await s.sign({{name:'RSA-PSS',saltLength:0}},pssKey,msg))==='{pss0}',
          await s.verify({{name:'RSA-PSS',saltLength:32}},pssPub,unhex('{pss32}'),msg),
          await s.verify({{name:'RSA-PSS',saltLength:31}},pssPub,unhex('{pss32}'),msg),
          await fails(s.sign({{name:'RSA-PSS',saltLength:223}},pssKey,msg)));
        const oaepAlg={{name:'RSA-OAEP',hash:'SHA-256'}};
        const oaepKey=await s.importKey('pkcs8',pkcs8,oaepAlg,false,['decrypt']);
        const oaepPub=await s.importKey('spki',spki,oaepAlg,false,['encrypt']);
        out.push(hex(await s.decrypt({{name:'RSA-OAEP',label:unhex('{label}')}},oaepKey,unhex('{oaep}')))==='{plain}',
          await fails(s.decrypt({{name:'RSA-OAEP'}},oaepKey,unhex('{oaep}'))));
        // Labels need not be UTF-8.
        const binary=new Uint8Array([0xff,0x00,0xfe]);
        const c=await s.encrypt({{name:'RSA-OAEP',label:binary}},oaepPub,unhex('{plain}'));
        out.push(c.byteLength, hex(await s.decrypt({{name:'RSA-OAEP',label:binary}},oaepKey,c))==='{plain}',
          await fails(s.encrypt({{name:'RSA-OAEP'}},oaepPub,unhex('{plain}00'))));
        return out.join('|');"#,
        pkcs8 = rsa_kat::PKCS8,
        spki = rsa_kat::SPKI,
        signed = rsa_kat::SIGNED,
        pkcs1 = rsa_kat::PKCS1_SIGNATURES[1],
        pss0 = rsa_kat::PSS_UNSALTED_SIGNATURES[1],
        pss32 = rsa_kat::PSS_SALTED_SIGNATURES[1],
        label = rsa_kat::OAEP_LABEL,
        oaep = rsa_kat::OAEP_LABELED_CIPHERTEXTS[1],
        plain = rsa_kat::OAEP_PLAINTEXTS[1],
    );
    let out = run(&env, &body);
    assert_eq!(
        out,
        "true|true|2048|true|true|true|DataError|DataError|true|true|false|OperationError|true|OperationError|256|true|OperationError"
    );
}

#[test]
fn the_kems_round_trip_and_reject_what_the_spec_rejects() {
    let server = Server::new();
    let env = Env::new(&server.url);
    let out = run(
        &env,
        r#"const s=crypto.subtle, out=[];
        const all=['decapsulateBits','encapsulateKey','decapsulateKey','encapsulateBits'];
        for (const name of ['ML-KEM-512','ML-KEM-768','ML-KEM-1024','MLKEM768-P256','MLKEM768-X25519','MLKEM1024-P384']) {
          const pair=await s.generateKey(name,true,all);
          const {ciphertext,sharedKey}=await s.encapsulateBits(name,pair.publicKey);
          const again=await s.importKey('raw-seed',await s.exportKey('raw-seed',pair.privateKey),name,false,['decapsulateBits']);
          const back=await s.decapsulateBits(name,again,ciphertext);
          const wrapped=await s.encapsulateKey(name,pair.publicKey,{name:'AES-GCM',length:256},true,['encrypt']);
          const opened=await s.decapsulateKey(name,pair.privateKey,wrapped.ciphertext,'AES-GCM',true,['decrypt']);
          out.push(name, ciphertext.byteLength, sharedKey.byteLength, hex(back)===hex(sharedKey),
            hex(await s.exportKey('raw',wrapped.sharedKey))===hex(await s.exportKey('raw',opened)), pair.privateKey.usages.join());
          // A wrong ciphertext of the right length is not an error: it decapsulates to the implicit-rejection key.
          const wrong=new Uint8Array(ciphertext); wrong[0]^=1;
          const r1=await s.decapsulateBits(name,pair.privateKey,wrong), r2=await s.decapsulateBits(name,pair.privateKey,wrong);
          out.push(r1.byteLength===32 && hex(r1)!==hex(sharedKey) && hex(r1)===hex(r2));
          out.push(await fails(s.decapsulateBits(name,pair.privateKey,ciphertext.slice(1))));
          // A non-extractable private key exports in no format.
          const locked=await s.importKey('raw-seed',await s.exportKey('raw-seed',pair.privateKey),name,false,['decapsulateBits']);
          for (const f of ['raw-seed','pkcs8','jwk','raw','spki','raw-public']) out.push(await fails(s.exportKey(f,locked)));
          // A private JWK whose pub is another key's is a DataError.
          const other=await s.generateKey(name,true,all);
          const jwk=await s.exportKey('jwk',pair.privateKey), jwkOther=await s.exportKey('jwk',other.privateKey);
          out.push(await fails(s.importKey('jwk',{...jwk,pub:jwkOther.pub},name,true,['decapsulateBits'])));
        }
        // Key material of a deserialized CryptoKey must have its algorithm's length (structuredClone of a forged key fails).
        const pk=(await s.generateKey('ML-KEM-768',true,all)).publicKey;
        out.push((await s.exportKey('raw-public',structuredClone(pk))).byteLength);
        return out.join('|');"#,
    );
    let locked = "InvalidAccessError|".repeat(6);
    let mut expected = String::new();
    for (name, ct) in [
        ("ML-KEM-512", 768),
        ("ML-KEM-768", 1088),
        ("ML-KEM-1024", 1568),
        ("MLKEM768-P256", 1153),
        ("MLKEM768-X25519", 1120),
        ("MLKEM1024-P384", 1665),
    ] {
        expected += &format!(
            "{name}|{ct}|32|true|true|decapsulateKey,decapsulateBits|true|OperationError|{locked}DataError|"
        );
    }
    expected += "1184";
    assert_eq!(out, expected);
}

#[test]
fn crypto_keys_are_structured_cloneable() {
    let server = Server::new();
    let env = Env::new(&server.url);
    let out = run(
        &env,
        r#"const s=crypto.subtle, out=[];
        const hk=await s.generateKey({name:'HMAC',hash:'SHA-512'},true,['sign']);
        const pair=await s.generateKey({name:'ECDSA',namedCurve:'P-256'},false,['sign','verify']);
        const {key, nested:[priv, again]}=structuredClone({key:hk, nested:[pair.privateKey, pair.privateKey]});
        out.push(key instanceof CryptoKey, key!==hk, priv===again, priv.extractable, priv.usages.join(), JSON.stringify(key.algorithm));
        out.push(hex(await s.exportKey('raw',key))===hex(await s.exportKey('raw',hk)));
        const sig=await s.sign({name:'ECDSA',hash:'SHA-256'},priv,new Uint8Array([1]));
        out.push(await s.verify({name:'ECDSA',hash:'SHA-256'},pair.publicKey,sig,new Uint8Array([1])));
        // A forged tag is not a key: Chrome 158 clones `{[Symbol.toStringTag]:'CryptoKey'}` as the plain record it is
        // (symbol keys are skipped, the tag is not read), which is no CryptoKey and no key anything accepts. A real
        // platform object that cannot be cloned (a Window, a function) still throws.
        const forged = structuredClone({[Symbol.toStringTag]:'CryptoKey', usages:['sign']});
        out.push(!(forged instanceof CryptoKey) && Object.getPrototypeOf(forged) === Object.prototype && Object.getOwnPropertySymbols(forged).length === 0);
        out.push(await s.sign({name:'HMAC'}, forged, new Uint8Array([1])).then(() => 'signed', (e) => e.name));
        try { structuredClone(window); out.push('cloned'); } catch (e) { out.push(e.name); }
        return out.join('|');"#,
    );
    assert_eq!(out, "true|true|true|false|sign|{\"name\":\"HMAC\",\"length\":1024,\"hash\":{\"name\":\"SHA-512\"}}|true|true|true|TypeError|DataCloneError");
}

#[test]
fn compression_streams_round_trip_every_format() {
    let server = Server::new();
    let env = Env::new(&server.url);
    assert_eq!(env.eval("(d => typeof (d.get || d.value) === 'function' && !d.enumerable)(Object.getOwnPropertyDescriptor(globalThis,'CompressionStream'))"), "true");
    let out = run(
        &env,
        r#"const out=[], te=new TextEncoder();
        const text='hello compression '.repeat(200);
        const pipe=async(stream,chunks)=>{
          const w=stream.writable.getWriter(); const r=stream.readable.getReader(); const parts=[];
          const reading=(async()=>{for(;;){const {value,done}=await r.read(); if(done) break; parts.push(value);}})();
          for (const c of chunks) w.write(c); w.close();
          await reading;
          const total=parts.reduce((n,p)=>n+p.length,0), all=new Uint8Array(total); let at=0;
          for (const p of parts) { if(!(p instanceof Uint8Array)) throw new Error('not bytes'); all.set(p,at); at+=p.length; }
          return all;
        };
        for (const format of ['gzip','deflate','deflate-raw']) {
          const packed=await pipe(new CompressionStream(format),[te.encode(text.slice(0,100)),te.encode(text.slice(100)).buffer]);
          // Decompress one byte at a time.
          const unpacked=await pipe(new DecompressionStream(format),[...packed].map(b=>new Uint8Array([b])));
          out.push(format+':'+(packed.length<text.length)+':'+(new TextDecoder().decode(unpacked)===text)+':'+(format==='deflate-raw'?'':hex(packed.slice(0,2))));
        }
        const viaBlob=await new Response(new Blob([await pipe(new CompressionStream('gzip'),[te.encode('blob')])]).stream()
          .pipeThrough(new DecompressionStream('gzip'))).text();
        out.push(viaBlob);
        try { new CompressionStream('bogus'); } catch (e) { out.push(e.name); }
        try { new DecompressionStream(); } catch (e) { out.push(e.name); }
        out.push(await fails(pipe(new DecompressionStream('deflate'),[new Uint8Array([1,2,3,4])])));
        out.push(await fails(pipe(new CompressionStream('deflate'),['text'])));
        const good=await pipe(new CompressionStream('deflate'),[te.encode('abc')]);
        out.push(await fails(pipe(new DecompressionStream('deflate'),[good.slice(0,-1)])));
        out.push(await fails(pipe(new DecompressionStream('deflate'),[good,new Uint8Array([0])])));
        // Brotli compresses too: a stream of the encoder's own, read back by the decoder.
        const br=await pipe(new CompressionStream('brotli'),[te.encode(text.slice(0,100)),te.encode(text.slice(100))]);
        const unbr=await pipe(new DecompressionStream('brotli'),[br]);
        out.push('brotli:'+(br.length<text.length)+':'+(new TextDecoder().decode(unbr)===text));
        out.push(Object.prototype.toString.call(new CompressionStream('gzip')));
        return out.join('|');"#,
    );
    assert_eq!(
        out,
        "gzip:true:true:1f8b|deflate:true:true:789c|deflate-raw:true:true:|blob|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|brotli:true:true|[object CompressionStream]"
    );
}

#[test]
fn navigator_storage_reports_usage_and_no_persistence() {
    let server = Server::new();
    let env = Env::new(&server.url);
    let out = run(
        &env,
        r#"const out=[navigator.storage===navigator.storage, navigator.storage instanceof StorageManager];
        localStorage.setItem('ab','cd');
        const e=await navigator.storage.estimate();
        out.push(Object.keys(e).join(), e.usage, e.quota>1e9, await navigator.storage.persisted(), await navigator.storage.persist());
        out.push(await fails(StorageManager.prototype.estimate.call({})));
        try { new StorageManager(); } catch (err) { out.push(err.name); }
        out.push(Object.keys(StorageManager.prototype).join(), StorageManager.length);
        return out.join('|');"#,
    );
    assert_eq!(
        out,
        "true|true|quota,usage,usageDetails|8|true|false|false|TypeError|TypeError|estimate,persisted,getDirectory,persist|0"
    );
}

#[test]
fn dedicated_worker_file_system_interfaces_are_own_data_properties() {
    let server = Server::new();
    let env = Env::new(&server.url);
    let script = r#"
        const names = ['FileSystemHandle', 'FileSystemDirectoryHandle', 'FileSystemFileHandle',
                       'FileSystemWritableFileStream', 'FileSystemSyncAccessHandle'];
        const valid = names.every(name => {
            const d = Object.getOwnPropertyDescriptor(self, name);
            return d && !('get' in d) && !('set' in d) && d.writable && !d.enumerable && d.configurable &&
                typeof d.value === 'function' && d.value === self[name] &&
                !Object.hasOwn(WorkerGlobalScope.prototype, name) &&
                !Object.hasOwn(DedicatedWorkerGlobalScope.prototype, name);
        });
        self.FileSystemHandle = 42;
        postMessage([valid, self.FileSystemHandle === 42,
                     delete self.FileSystemHandle, !('FileSystemHandle' in self)].join());
    "#;
    env.eval(&format!(
        "globalThis.answer = ''; const worker = new Worker(URL.createObjectURL(new Blob([{}], {{type:'text/javascript'}})));
         worker.onmessage = e => answer = e.data; worker.onerror = e => answer = e.message;",
        serde_json_string(script)
    ));
    env.until("answer.length > 0");
    assert_eq!(env.eval("answer"), "true,true,true,true");
}

#[test]
fn dedicated_workers_expose_streams_file_reader_crypto_keys_and_storage() {
    let server = Server::new();
    let env = Env::new(&server.url);
    let script = r#"(async () => {
        const out = [typeof ReadableStream, typeof TransformStream, typeof WritableStream, typeof CountQueuingStrategy,
          typeof TextEncoderStream, typeof CompressionStream, typeof FileReader, typeof CryptoKey, typeof StorageManager];
        const chunks = [];
        await new ReadableStream({start(c) { c.enqueue('a'); c.enqueue('b'); c.close(); }})
          .pipeThrough(new TransformStream({transform(ch, c) { c.enqueue(ch.toUpperCase()); }}))
          .pipeTo(new WritableStream({write(ch) { chunks.push(ch); }}));
        out.push(chunks.join(''));
        out.push(await new Response(new Blob(['zip']).stream().pipeThrough(new CompressionStream('gzip'))
          .pipeThrough(new DecompressionStream('gzip'))).text());
        out.push(await new Promise((resolve) => {
          const r = new FileReader(); r.onload = () => resolve(r.result); r.readAsText(new Blob(['read']));
        }));
        const key = await crypto.subtle.generateKey({name: 'HMAC', hash: 'SHA-256'}, false, ['sign']);
        out.push(key instanceof CryptoKey, (await crypto.subtle.sign('HMAC', key, new Uint8Array(1))).byteLength);
        out.push(navigator.storage instanceof StorageManager, await navigator.storage.persisted(), 'persist' in navigator.storage);
        postMessage(out.join());
      })().catch((e) => postMessage('error ' + e));"#;
    env.eval(&format!(
        "globalThis.msgs=[]; globalThis.w=new Worker(URL.createObjectURL(new Blob([{}],{{type:'text/javascript'}})));
         w.onmessage=e=>msgs.push(e.data); w.onerror=e=>msgs.push('error:'+e.message);",
        serde_json_string(script)
    ));
    env.until("msgs.length >= 1");
    assert_eq!(
        env.eval("msgs[0]"),
        "function,function,function,function,function,function,function,function,function,AB,zip,read,true,32,true,false,false"
    );
    env.eval("w.terminate()");
    assert!(join_stopped(Duration::from_secs(5)), "the worker thread ends after terminate()");
}

fn serde_json_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[test]
fn file_stream_writes_observe_queued_bytes_and_abort_preserves_the_file() {
    let server = Server::new();
    let env = Env::new(&server.url);
    assert_eq!(run(&env, r#"
        const root = await navigator.storage.getDirectory();
        const entry = await root.getFileHandle('sequence.bin', {create:true});
        const bytes = async () => Array.from(new Uint8Array(await (await entry.getFile()).arrayBuffer())).join(',');
        const stream = await entry.createWritable();
        const writer = stream.getWriter(), view = Uint8Array.of(2);
        const first = writer.write(new Blob([Uint8Array.of(1)]));
        const second = writer.write(view);
        view[0] = 9;
        await Promise.all([first, second]);
        const beforeClose = await bytes();
        await writer.close();
        const discard = await entry.createWritable({keepExistingData:true});
        await discard.write(Uint8Array.of(7));
        await discard.abort();
        const final = await bytes();
        return [beforeClose, final, await root.isSameEntry(await navigator.storage.getDirectory())].join('|');
    "#), "|1,9|true");
}

/// `crypto.subtle`, `SubtleCrypto` and `CryptoKey` are `[SecureContext]`: absent (not undefined) in a
/// window that is not secure, present in one that is (WPT WebCryptoAPI/historical.any.js).
#[test]
fn subtle_crypto_is_absent_in_insecure_windows_only() {
    // One engine per thread: the first environment is dropped before the second is made.
    {
        let insecure = Env::new("http://subtle.test/");
        assert_eq!(
            insecure.eval(r#"['subtle' in crypto, crypto.subtle, 'SubtleCrypto' in globalThis, 'CryptoKey' in globalThis, typeof crypto.getRandomValues].join()"#),
            "false,,false,false,function"
        );
    }
    let secure = Env::new("https://subtle.test/");
    assert_eq!(
        secure.eval(r#"['subtle' in crypto, typeof crypto.subtle, 'SubtleCrypto' in globalThis, 'CryptoKey' in globalThis].join()"#),
        "true,object,true,true"
    );
}

/// The same in a dedicated worker of an insecure page: a worker of a non-secure creator is not a secure context
/// either (WPT WebCryptoAPI/historical.any.worker.html).
#[test]
fn subtle_crypto_is_absent_in_insecure_workers() {
    let env = Env::new("http://subtle.test/");
    let script = r#"postMessage(['subtle' in crypto, typeof crypto.subtle, 'SubtleCrypto' in self, 'CryptoKey' in self, typeof SubtleCrypto, typeof CryptoKey, self.isSecureContext].join());"#;
    env.eval(&format!(
        "globalThis.msgs=[]; globalThis.w=new Worker(URL.createObjectURL(new Blob([{}],{{type:'text/javascript'}})));
         w.onmessage=e=>msgs.push(e.data); w.onerror=e=>msgs.push('error:'+e.message);",
        serde_json_string(script)
    ));
    env.until("msgs.length >= 1");
    assert_eq!(env.eval("msgs[0]"), "false,undefined,false,false,undefined,undefined,false");
    env.eval("w.terminate()");
    assert!(join_stopped(Duration::from_secs(5)), "the worker thread ends after terminate()");
}
