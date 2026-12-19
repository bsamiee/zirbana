# --- [DECLARATIONS] --------------------------------------------------------------------

from zirbana import _generated, _kernel

__all__ = ["ec2", "object_storage", "rds", "route53", "s3"]

def s3(bucket: str, /, *, region: str | None = None) -> _generated.BucketAwsS3:
    """An existing Amazon S3 bucket.

    Args:
        region: AWS region. When omitted the AWS SDK resolves the region.
    """
    return _kernel.written({"aws.s3": {"bucket": bucket, **({"region": region} if region is not None else {})}})

def ec2(*, instance_type: str, region: str, zone: str | None = None) -> _generated.CapacityAwsEc2:
    return _kernel.written({"aws.ec2": {"instanceType": instance_type, "region": region, **({"zone": zone} if zone is not None else {})}})

def rds(*, class_: str, region: str) -> _generated.FormAwsRds:
    return _kernel.written({"aws.rds": {"class": class_, "region": region}})

def object_storage(*, region: str) -> _generated.FormAwsObjectStorage:
    return _kernel.written({"aws.objectStorage": {"region": region}})

def route53(domain: str, /, *, hosted_zone: str, region: str | None = None) -> _generated.ZoneAwsRoute53:
    """A Route 53 hosted zone, read by hosted zone ID with the AWS credential.

    Args:
        domain: The identity of the zone, including its domain.
        hosted_zone: The Route 53 hosted zone ID, which distinguishes zones with the same domain.
        region: The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint.
    """
    return _kernel.written({"aws.route53": {"id": _generated.ZoneId(_kernel.named("zone", domain, "aws.route53", "domain")), "hostedZone": hosted_zone, **({"region": region} if region is not None else {})}})
