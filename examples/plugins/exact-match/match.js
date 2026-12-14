function evaluate({ observation, experiment, config }) {
  const normalize = value => {
    const text = typeof value === "string" ? value : JSON.stringify(value);
    return config.ignoreCase ? text.toLowerCase() : text;
  };
  const reference = experiment?.itemExpectedOutput ?? config.expected;
  const value = normalize(observation.output) === normalize(reference);
  return { scores: [{ name: "Exact match", dataType: "BOOLEAN", value }] };
}
