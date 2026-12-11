"""E2B compatibility process. Only the selected sandbox credential enters this process."""
import json
import os
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT / "compat"))
sys.dont_write_bytecode = True

from e2b import Sandbox
from e2b.sandbox.commands.command_handle import CommandExitException


def connection(profile):
    provider = profile["provider"]
    region = profile["region"]
    if provider == "aliyun":
        domain = f"{region}.sandbox.aliyuncs.com"
    elif provider == "tencent":
        domain = f"{region}.tencentags.com"
    elif provider == "volcengine" and region == "cn-beijing":
        domain = "vefaas-e2b.sandbox-cn-beijing.volcapig.com"
    else:
        raise ValueError("Unknown domestic sandbox endpoint")
    return {"api_url": "https://api." + domain, "domain": domain,
            "api_key": os.environ["CONFUSE_SANDBOX_KEY"], "request_timeout": 12}


def sdk_options(profile):
    options = connection(profile)
    if profile["provider"] == "volcengine":
        options["api_headers"] = {"X-VeFaaS-Function-Id": profile["template"]}
    return options


def operate(profile, request):
    options = sdk_options(profile)
    op = request["op"]
    if op == "test":
        Sandbox.list(limit=1, **options).next_items()
        return True
    if op == "start":
        sandbox = Sandbox.create(template=profile["template"], timeout=request["lifetime"],
                                 allow_internet_access=True, **options)
        receipt = Path(request["receipt"])
        try:
            temporary = receipt.with_suffix(".tmp")
            temporary.write_text(json.dumps({"id": sandbox.sandbox_id, "profile": profile}))
            temporary.replace(receipt)
        except BaseException:
            sandbox.kill()
            raise
        return sandbox.sandbox_id
    sandbox_id = request["sandbox"]
    if not isinstance(sandbox_id, str) or not re.fullmatch(r"[a-zA-Z0-9_-]{1,200}", sandbox_id):
        raise ValueError("Invalid sandbox identifier")
    if op == "stop":
        return Sandbox.kill(sandbox_id, **options)
    sandbox = Sandbox.connect(sandbox_id, **options)
    if op == "exec":
        try:
            # Omitting the user lets envd use the sandbox template's default.
            user = {"user": request["user"]} if request["user"] is not None else {}
            result = sandbox.commands.run(request["command"], envs=request["env"],
                                          cwd=request["cwd"], timeout=request["timeout"], **user)
        except CommandExitException as error:
            result = error
        return {"stdout": result.stdout, "stderr": result.stderr, "return_code": result.exit_code}
    if op == "put":
        source = Path(request["local"])
        with source.open("rb") as stream:
            sandbox.files.write(request["remote"], stream, user="root")
        return True
    if op == "get":
        remote = request["remote"]
        data = sandbox.files.read(remote, format="bytes", user="root")
        if len(data) > request["maxBytes"]:
            raise ValueError("Sandbox output exceeds the download size limit")
        Path(request["local"]).write_bytes(data)
        return True
    raise ValueError("Unknown sandbox operation")


def main():
    data = json.load(sys.stdin)
    try:
        result = operate(data["profile"], data["request"])
    except Exception as error:
        # SDK errors can contain response bodies and request headers.
        if isinstance(error, ValueError):
            failure = "The sandbox returned invalid data or exceeds an output limit"
        else:
            failure = f"{type(error).__name__} during {data['request']['op']}"
        print(json.dumps({"error": failure}))
    else:
        print(json.dumps({"result": result}))


if __name__ == "__main__":
    main()
