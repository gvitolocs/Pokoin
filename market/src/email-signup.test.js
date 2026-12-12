import assert from 'node:assert/strict';
import test from 'node:test';
import {
  authErrorMessage,
  classifyVerifyError,
  EMAIL_UNAVAILABLE_MESSAGE,
  emailUnavailableError,
  isEmailUnavailable,
  isNativeVerifiedReturn,
  isPendingLoginError,
  RESEND_COOLDOWN_MS,
  resendCooldownRemainingMs,
  showsEmailUnavailable,
  signupTokenFromSearch,
  verificationEmailNotSent,
} from './email-signup.js';

test('signupTokenFromSearch reads the verification link token', () => {
  assert.equal(
    signupTokenFromSearch('?signupToken=abc123&from=%2Fprofile'),
    'abc123',
  );
  assert.equal(signupTokenFromSearch('?from=%2Fprofile'), null);
  assert.equal(signupTokenFromSearch('?signupToken='), null);
  assert.equal(signupTokenFromSearch(''), null);
  assert.equal(signupTokenFromSearch(undefined), null);
});

test('isNativeVerifiedReturn detects the Firebase action-code return', () => {
  assert.equal(isNativeVerifiedReturn('?verified=1'), true);
  assert.equal(isNativeVerifiedReturn('?verified=0'), false);
  assert.equal(isNativeVerifiedReturn(''), false);
});

test('pending login failures are exactly the no-active-account codes', () => {
  assert.equal(isPendingLoginError('auth/invalid-credential'), true);
  assert.equal(isPendingLoginError('auth/invalid-login-credentials'), true);
  assert.equal(isPendingLoginError('auth/user-not-found'), true);
  assert.equal(isPendingLoginError('auth/wrong-password'), true);
  assert.equal(isPendingLoginError('auth/popup-blocked'), false, 'Google popup failures are not pending signups');
  assert.equal(isPendingLoginError('auth/too-many-requests'), false);
  assert.equal(isPendingLoginError(''), false);
  assert.equal(isPendingLoginError(undefined), false);
});

test('verify callback errors classify by backend code', () => {
  assert.deepEqual(
    classifyVerifyError({ message: 'link expired', body: { code: 'expired_token' } }),
    { kind: 'expired', message: 'link expired' },
  );
  assert.deepEqual(
    classifyVerifyError({ message: 'already used', body: { code: 'already_verified' } }),
    { kind: 'already_verified', message: 'already used' },
  );
  assert.deepEqual(
    classifyVerifyError({ message: 'bad link', body: { code: 'invalid_token' } }),
    { kind: 'invalid', message: 'bad link' },
  );
  assert.deepEqual(
    classifyVerifyError({ message: 'Request failed (500)', body: {} }),
    { kind: 'generic', message: 'Request failed (500)' },
  );
  assert.deepEqual(
    classifyVerifyError(new Error('network down')),
    { kind: 'generic', message: 'network down' },
  );
  assert.deepEqual(classifyVerifyError(undefined), { kind: 'generic', message: 'Email verification failed.' });
});

test('resend cooldown never goes negative', () => {
  const now = 1_000_000;
  assert.equal(resendCooldownRemainingMs(now, now), RESEND_COOLDOWN_MS);
  assert.equal(resendCooldownRemainingMs(now - 10_000, now), RESEND_COOLDOWN_MS - 10_000);
  assert.equal(resendCooldownRemainingMs(now - RESEND_COOLDOWN_MS, now), 0);
  assert.equal(resendCooldownRemainingMs(now - 10 * RESEND_COOLDOWN_MS, now), 0);
});

test('authErrorMessage hides raw Firebase text behind words a person can act on', () => {
  assert.equal(
    authErrorMessage({ message: 'Firebase: Error (auth/network-request-failed).' }),
    'Could not reach the sign-in service. Check your connection and try again.',
  );
  assert.equal(authErrorMessage({ code: 'auth/wrong-password', message: 'x' }), 'Email or password is not right.');
  assert.equal(authErrorMessage({ message: 'Firebase: Error (auth/some-new-code).' }, 'Sign in failed.'), 'Sign in failed.');
  assert.equal(authErrorMessage({ message: 'Verify your email first.' }), 'Verify your email first.');
  assert.equal(authErrorMessage(null, 'Registration failed.'), 'Registration failed.');
});

test('only a skipped confirmation mail counts as not sent', () => {
  assert.equal(verificationEmailNotSent({ verificationEmail: { ok: false, skipped: true } }), true);
  assert.equal(verificationEmailNotSent({ verificationEmail: { ok: false } }), false);
  assert.equal(verificationEmailNotSent({ verificationEmail: { ok: true } }), false);
  assert.equal(verificationEmailNotSent({ ok: true }), false);
  assert.equal(verificationEmailNotSent(null), false);
  assert.equal(verificationEmailNotSent(undefined), false);
});

test('a mail that went out brings the check-your-email screen back', () => {
  assert.equal(verificationEmailNotSent({ verificationEmail: { ok: true, id: 'x' } }), false);
});

test('a mail that could not be sent is the same whether the page or the API said so', () => {
  assert.equal(isEmailUnavailable(emailUnavailableError()), true);
  assert.equal(isEmailUnavailable({ status: 503, body: { code: 'email_unavailable' } }), true);
  assert.equal(isEmailUnavailable({ status: 503, body: {} }), false);
  assert.equal(isEmailUnavailable(undefined), false);
});

test('a 429 inside the minute is read against what this tab remembers', () => {
  assert.equal(showsEmailUnavailable(emailUnavailableError(), true), true);
  assert.equal(showsEmailUnavailable(emailUnavailableError(), false), true);
  assert.equal(showsEmailUnavailable({ status: 503, body: { code: 'email_unavailable' } }, false), true);
  assert.equal(showsEmailUnavailable({ status: 429, body: { retryAfterSec: 30 } }, true), true);
  assert.equal(showsEmailUnavailable({ status: 429, body: { retryAfterSec: 30 } }, false), false);
  assert.equal(showsEmailUnavailable({ status: 429, body: {} }, undefined), false);
});

test('another refusal is not about the mail, remembered or not', () => {
  for (const mailUnavailable of [true, false]) {
    assert.equal(showsEmailUnavailable({ status: 409, body: { code: 'email_already_pending' } }, mailUnavailable), false);
    assert.equal(showsEmailUnavailable({ status: 500, body: {} }, mailUnavailable), false);
    assert.equal(showsEmailUnavailable(new Error('The network request failed.'), mailUnavailable), false);
    assert.equal(showsEmailUnavailable(undefined, mailUnavailable), false);
  }
});

test('the visitor hears one sentence when a confirmation mail could not be sent', () => {
  assert.equal(authErrorMessage(emailUnavailableError(), 'Registration failed.'), EMAIL_UNAVAILABLE_MESSAGE);
  assert.equal(
    authErrorMessage({ status: 503, body: { code: 'email_unavailable' }, message: 'the relay refused us' }, 'Sign in failed.'),
    EMAIL_UNAVAILABLE_MESSAGE,
  );
});

test('that sentence offers the way in that still works', () => {
  assert.match(EMAIL_UNAVAILABLE_MESSAGE, /Google/);
});
