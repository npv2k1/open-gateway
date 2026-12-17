interface IssuedKey {
  name: string;
  raw_key: string;
}

// The server returns plaintext only once. Never throw away successful results on a later failure.
export async function issueKeys(names: string[], issue: (name: string) => Promise<IssuedKey>) {
  const issued: IssuedKey[] = [];
  for (const name of names) {
    try {
      issued.push(await issue(name));
    } catch (error) {
      return {
        issued,
        remaining: names.slice(issued.length),
        error: error instanceof Error ? error.message : 'Key creation failed.',
      };
    }
  }
  return { issued, remaining: [], error: null };
}
